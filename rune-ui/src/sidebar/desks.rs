//! Roster agent desks tile grid + active `DeskTree` + `methods::DeskOpen` RPC.
//!
//! Ports `components/sidebar/Desks.tsx` and `lib/desks.ts`.
//! Owned by the `sidebar-desks` lane.

use std::collections::{BTreeMap, BTreeSet};

use rune::{Color, Cursor, Cx, El, Side, Tx, col, el, row, text};

use crate::app::{Route, State, navigate};
use crate::sidebar::agent_tree::{agent_tree_row, fetch_tree};
use crate::sidebar::chrome::sidebar_popout_button;
use crate::sidebar::session_tree::{is_session_running, subtrees};
use crate::sidebar::store::refresh_sessions;
use crate::theme::{self, Tok, text_px, text_xs, weight};
use crate::ui::{TooltipOptions, tooltip_with};
use crate::wire::Event;
use crate::wire::methods::{AgentsList, DeckList, DeskOpen};
use crate::wire::types::{
    AgentState, AgentStatus, AgentSummary, DeckSummary, SessionKind, SessionSummary, StreamControl,
};

/// Default page limit for `deck_list` (mirrors `useDecksList(50, true)` in `PinnedDecks.tsx`).
const DECK_LIST_LIMIT: u32 = 50;

/// State owned by the `sidebar-desks` lane (`State::sidebar.desks`).
#[derive(Default)]
pub struct DesksState {
    pub agents: Vec<AgentSummary>,
    pub decks: Vec<DeckSummary>,
    pub loading: bool,
    pub opening_agent: Option<String>,
    pub active_desk_agent: Option<String>,
    pub deck_menu_id: Option<String>,
    // Request sequence fences so out-of-order RPC replies cannot overwrite newer state.
    agents_req_seq: u64,
    decks_req_seq: u64,
    open_req_seq: u64,
}

/// One sidebar desk derived from an active roster agent (`Desk` in `lib/desks.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desk {
    /// Current desk session id (`AgentSummary.desk`), or `None` until opened via `desk_open`.
    pub id: Option<String>,
    /// Roster agent file stem (`AgentSummary.file.name`).
    pub name: String,
    /// Display title (`AgentSummary.file.title`).
    pub title: String,
    /// Optional primary graph role label from `AgentSummary.file.roles`.
    pub role: Option<String>,
    /// Roster status (`working`, `blocked`, `paused`, `unreachable`, `idle`).
    pub status: AgentStatus,
    /// Convenience mirror of `status == AgentStatus::Working` (matching `Desk.working`).
    pub working: bool,
}

/// Build the ordered sidebar desks list from `agents_list` (`deskList` in `lib/desks.ts`):
/// every active roster agent (excluding `proposed` and `invalid`), with `"theuth"` first.
pub fn desk_list(agents: &[AgentSummary]) -> Vec<Desk> {
    let mut out: Vec<Desk> = agents
        .iter()
        .filter(|a| !matches!(a.status, AgentStatus::Proposed | AgentStatus::Invalid))
        .map(|a| Desk {
            id: a.desk.clone(),
            name: a.file.name.clone(),
            title: a.file.title.clone(),
            role: a
                .file
                .roles
                .as_ref()
                .and_then(|roles| roles.first())
                .map(|r| r.trim())
                .filter(|r| !r.is_empty())
                .map(ToOwned::to_owned),
            status: a.status,
            working: a.status == AgentStatus::Working,
        })
        .collect();
    // Stable sort putting `"theuth"` first while preserving relative server order otherwise.
    out.sort_by_key(|d| usize::from(d.name != "theuth"));
    out
}

/// Map current desk session id -> roster agent name for desks that have an open session
/// (`deskSessions` in `lib/desks.ts`).
pub fn desk_sessions(desks: &[Desk]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for d in desks {
        if let Some(id) = &d.id {
            map.insert(id.clone(), d.name.clone());
        }
    }
    map
}

/// Tile text per name (`deskLabels` in `Desks.tsx`): the first character, or, for names sharing
/// that prefix, the shortest prefix (<= 3 chars) no other name shares; first character uppercased.
pub fn desk_labels(names: &[&str]) -> Vec<String> {
    let lower: Vec<Vec<char>> = names
        .iter()
        .map(|n| n.to_lowercase().chars().collect())
        .collect();

    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mut k = 1usize;
            while k < 3 {
                let len_i = k.min(lower[i].len());
                let prefix_i = &lower[i][..len_i];
                let collides = lower.iter().enumerate().any(|(j, other)| {
                    if j == i {
                        return false;
                    }
                    let len_j = k.min(other.len());
                    &other[..len_j] == prefix_i
                });
                if !collides {
                    break;
                }
                k += 1;
            }

            let mut chars = name.chars().take(k);
            let mut label = String::new();
            if let Some(first) = chars.next() {
                for ch in first.to_uppercase() {
                    label.push(ch);
                }
                for rest in chars {
                    for ch in rest.to_lowercase() {
                        label.push(ch);
                    }
                }
            }
            label
        })
        .collect()
}

/// Whether a subagent `AgentState` is live (`live` in `lib/session-tree.ts`).
pub fn agent_state_is_live(state: &AgentState) -> bool {
    matches!(
        state,
        AgentState::Running | AgentState::Awaiting { .. } | AgentState::Approval { .. }
    )
}

/// Kick off initial `agents_list` and `deck_list` RPC fetches.
pub fn start(s: &mut State) {
    refresh_agents(s);
    refresh_decks(s);
}

/// Refresh roster agents via `methods::AgentsList`.
pub fn refresh_agents(s: &mut State) {
    s.sidebar.desks.agents_req_seq = s.sidebar.desks.agents_req_seq.wrapping_add(1);
    let seq = s.sidebar.desks.agents_req_seq;
    s.sidebar.desks.loading = true;
    s.rpc.call::<AgentsList>((), move |s, res, _tx| {
        if s.sidebar.desks.agents_req_seq != seq {
            return;
        }
        s.sidebar.desks.loading = false;
        if let Ok(agents) = res {
            s.sidebar.desks.agents = agents;
        }
    });
}

/// Refresh decks via `methods::DeckList` (shared by `PinnedDecks` and `LibraryPopover`).
pub fn refresh_decks(s: &mut State) {
    s.sidebar.desks.decks_req_seq = s.sidebar.desks.decks_req_seq.wrapping_add(1);
    let seq = s.sidebar.desks.decks_req_seq;
    s.rpc
        .call::<DeckList>((Some(DECK_LIST_LIMIT),), move |s, res, _tx| {
            if s.sidebar.desks.decks_req_seq != seq {
                return;
            }
            if let Ok(decks) = res {
                s.sidebar.desks.decks = decks;
            }
        });
}

/// React to `DecksChanged`, `AgentGraph`, `TasksChanged`, `RosterAttention`, and stream lag events.
pub fn on_event(s: &mut State, ev: &Event, _tx: &mut Tx) {
    match ev {
        Event::DecksChanged(_) => refresh_decks(s),
        Event::AgentGraph(_) | Event::TasksChanged(_) | Event::RosterAttention(_) => {
            refresh_agents(s);
        }
        Event::RpcStream(StreamControl::Lagged(_)) => {
            refresh_agents(s);
            refresh_decks(s);
        }
        _ => {}
    }
}

/// Open (or focus) an agent's desk session via `methods::DeskOpen` and navigate to `Route::Session`.
pub fn open_desk(s: &mut State, agent_name: String, tx: &mut Tx) {
    // If the roster already reports a desk session id for this agent, focus it directly
    // (mirroring `Desks.tsx`'s `<Link to="/c/$session">` fast path when `id !== null`).
    if let Some(existing_desk_id) = s
        .sidebar
        .desks
        .agents
        .iter()
        .find(|a| a.file.name == agent_name)
        .and_then(|a| a.desk.clone())
        .filter(|id| !id.is_empty())
    {
        s.sidebar.desks.opening_agent = None;
        s.sidebar.desks.active_desk_agent = Some(agent_name);
        fetch_tree(s, existing_desk_id.clone());
        navigate(s, Route::Session(existing_desk_id), tx);
        return;
    }

    // Avoid duplicate in-flight `desk_open` calls for the same agent (`disabled={open.isPending}`).
    if s.sidebar.desks.opening_agent.as_deref() == Some(agent_name.as_str()) {
        return;
    }

    s.sidebar.desks.open_req_seq = s.sidebar.desks.open_req_seq.wrapping_add(1);
    let seq = s.sidebar.desks.open_req_seq;
    s.sidebar.desks.opening_agent = Some(agent_name.clone());

    let name_for_cb = agent_name.clone();
    s.rpc.call::<DeskOpen>((agent_name,), move |s, res, tx| {
        if s.sidebar.desks.open_req_seq != seq {
            return;
        }
        s.sidebar.desks.opening_agent = None;
        match res {
            Ok(session_id) => {
                s.sidebar.desks.active_desk_agent = Some(name_for_cb.clone());
                if let Some(agent) = s
                    .sidebar
                    .desks
                    .agents
                    .iter_mut()
                    .find(|a| a.file.name == name_for_cb)
                {
                    agent.desk = Some(session_id.clone());
                }
                refresh_agents(s);
                refresh_sessions(s);
                fetch_tree(s, session_id.clone());
                navigate(s, Route::Session(session_id), tx);
            }
            Err(err) => {
                s.new_chat.status_notice = Some(format!(
                    "Could not open \"{name_for_cb}\" desk: {err}"
                ));
            }
        }
    });
}

/// Render the expanded sidebar "Agents" tile grid and active `DeskTree` (returns `None` when empty).
pub fn desks_section(s: &State, cx: &mut Cx<State>) -> Option<El> {
    if s.sidebar.desks.agents.is_empty() {
        return None;
    }
    let desks = desk_list(&s.sidebar.desks.agents);
    if desks.is_empty() {
        return None;
    }

    let t = *theme::tok(cx);
    let dark = cx.system_dark();
    let sessions = &s.sidebar.store.sessions;
    let by_id: BTreeMap<&str, &SessionSummary> =
        sessions.iter().map(|sess| (sess.id.as_str(), sess)).collect();
    let subs = subtrees(sessions);

    let names: Vec<&str> = desks.iter().map(|d| d.name.as_str()).collect();
    let labels = desk_labels(&names);

    let active_session = match &s.route {
        Route::Session(id) => Some(id.as_str()),
        Route::NewChat => None,
    };

    // Match `Desks.tsx`: the desk the open session belongs to (itself or a subagent of it);
    // fall back to `active_desk_agent` when explicitly set (e.g. headless scenes or right after click).
    let route_open_idx = active_session.and_then(|act| {
        desks.iter().position(|d| {
            d.id.as_deref().is_some_and(|desk_id| {
                desk_id == act
                    || subs
                        .get(desk_id)
                        .is_some_and(|kids| kids.iter().any(|k| k == act))
            })
        })
    });
    let open_idx = route_open_idx.or_else(|| {
        if active_session.is_some() {
            return None;
        }
        s.sidebar
            .desks
            .active_desk_agent
            .as_deref()
            .and_then(|active_name| desks.iter().position(|d| d.name == active_name))
    });

    // Section header: `px-2 pt-2 pb-1`, `text-[11px] font-medium uppercase tracking-wider text-fg-tertiary`
    let heading = row()
        .key("sidebar/desks/heading")
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .pt(8.0)
        .pb(4.0)
        .items_center()
        .child(
            text("AGENTS")
                .role("heading")
                .level(3)
                .font(text_px(11.0, 14.0, weight::MEDIUM).tracking(0.55))
                .color(t.fg_tertiary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    // Responsive tile grid (`grid-cols-[repeat(auto-fill,minmax(44px,1fr))] gap-1.5 px-1 pb-1`)
    let mut grid = el()
        .key("sidebar/desks/grid")
        .role("list")
        .label("Agents")
        .w_full()
        .min_w(0.0)
        .auto_fill_columns(44.0)
        .gap(6.0)
        .px(4.0)
        .pb(4.0);

    for (idx, desk) in desks.iter().enumerate() {
        let is_active = open_idx == Some(idx);
        let is_opening = s.sidebar.desks.opening_agent.as_deref() == Some(desk.name.as_str());
        let tile = desk_tile(
            s,
            t,
            desk,
            &labels[idx],
            &by_id,
            &subs,
            is_active,
            is_opening,
        );
        grid = grid.child(tile);
    }

    let mut section = col()
        .key("sidebar/desks")
        .w_full()
        .min_w(0.0)
        .child(heading)
        .child(grid);

    if let Some(open_desk_ref) = open_idx.and_then(|i| desks.get(i)) {
        if let Some(desk_id) = open_desk_ref.id.as_deref().filter(|id| !id.is_empty()) {
            if let Some(tree_el) = desk_tree(
                s,
                t,
                dark,
                desk_id,
                &open_desk_ref.name,
                active_session,
                &by_id,
                &subs,
            ) {
                section = section.child(tree_el);
            }
        }
    }

    Some(section)
}

#[allow(clippy::too_many_arguments)]
fn desk_tile(
    s: &State,
    t: Tok,
    desk: &Desk,
    monogram: &str,
    by_id: &BTreeMap<&str, &SessionSummary>,
    subs: &BTreeMap<String, Vec<String>>,
    active: bool,
    opening: bool,
) -> El {
    let activities = &s.sidebar.store.activities;
    let pending = &s.sidebar.store.pending;

    // Live running state from either roster status or the desk's own session.
    let session_running = desk
        .id
        .as_deref()
        .and_then(|id| by_id.get(id).copied())
        .is_some_and(|sess| is_session_running(sess, activities, pending));
    let busy = desk.working || session_running;

    // Running subagents & streams beneath this desk.
    let (sub_running, stream_running) = desk
        .id
        .as_deref()
        .and_then(|id| subs.get(id))
        .map(|kid_ids| {
            let mut total_live = 0usize;
            let mut streams_live = 0usize;
            for kid_id in kid_ids {
                if let Some(kid) = by_id.get(kid_id.as_str()).copied() {
                    if is_session_running(kid, activities, pending) {
                        total_live += 1;
                        if kid.kind == SessionKind::Stream {
                            streams_live += 1;
                        }
                    }
                }
            }
            (total_live, streams_live)
        })
        .unwrap_or((0, 0));
    let other_running = sub_running.saturating_sub(stream_running);

    let dot_color = if busy {
        t.status_success_fg
    } else if matches!(
        desk.status,
        AgentStatus::Blocked | AgentStatus::Paused | AgentStatus::Unreachable
    ) {
        t.status_warning_fg
    } else {
        t.fg_tertiary.alpha(0.40)
    };

    let state_word = if opening {
        "opening"
    } else if busy {
        "working"
    } else {
        match desk.status {
            AgentStatus::Blocked => "blocked",
            AgentStatus::Paused => "paused",
            AgentStatus::Unreachable => "unreachable",
            AgentStatus::Working => "working",
            AgentStatus::Idle | AgentStatus::Proposed | AgentStatus::Invalid => "idle",
        }
    };

    let mut state_parts = vec![state_word.to_owned()];
    if stream_running > 0 {
        state_parts.push(format!(
            "{stream_running} stream{} live",
            if stream_running == 1 { "" } else { "s" }
        ));
    }
    if other_running > 0 {
        state_parts.push(format!(
            "{other_running} subagent{} running",
            if other_running == 1 { "" } else { "s" }
        ));
    }
    let state_text = state_parts.join(", ");

    let display_name = if !desk.title.trim().is_empty() && desk.title.trim() != desk.name {
        format!("{} ({})", desk.title.trim(), desk.name)
    } else {
        desk.name.clone()
    };
    let tooltip_text = match &desk.role {
        Some(role) => format!("{display_name} · {role} · {state_text}"),
        None => format!("{display_name} · {state_text}"),
    };
    let aria_label = format!("{} desk, {state_text}", desk.name);

    let bg = if active {
        t.sidebar_accent
    } else {
        t.sidebar_accent.alpha(0.50)
    };
    let (border_w, border_c) = if active || opening {
        (1.5, t.sidebar_ring)
    } else {
        (1.0, t.sidebar_border)
    };
    let fg = if opening {
        t.status_success_fg
    } else if active {
        t.sidebar_accent_foreground
    } else {
        t.sidebar_foreground
    };

    let monogram_el = text(monogram.to_owned())
        .font(text_px(13.0, 16.0, weight::SEMIBOLD))
        .color(fg);
    let monogram_el = if opening {
        crate::sidebar::indicators::animate_pulse(monogram_el)
    } else {
        monogram_el
    };

    let dot_el = el()
        .key(format!("sidebar/desks/dot/{}", desk.name))
        .size(6.0, 6.0)
        .radius(9999.0)
        .fill(dot_color)
        .pin(None, Some(6.0), Some(6.0), None)
        .a11y_hidden();
    let dot_el = if busy {
        crate::sidebar::indicators::animate_pulse(dot_el)
    } else {
        dot_el
    };

    let mut tile = el()
        .key(format!("sidebar/desks/tile/{}", desk.name))
        .role("button")
        .label(aria_label)
        .w_full()
        .min_w(44.0)
        .h(44.0)
        .radius(10.0)
        .center()
        .fill(bg)
        .border(border_w, border_c)
        .focusable(!opening)
        .focus_ring(2.0, 0.0, t.sidebar_ring)
        .press_on_return()
        .unselectable()
        // Monogram centered in tile
        .child(monogram_el)
        // Top-right 6px status dot (`absolute top-1.5 right-1.5 size-1.5 rounded-full`)
        .child(dot_el);

    // Bottom-right running subagents count (`absolute right-1.5 bottom-1 text-[10px] font-bold text-info`)
    if sub_running > 0 {
        tile = tile.child(
            text(sub_running.to_string())
                .key(format!("sidebar/desks/count/{}", desk.name))
                .font(text_px(10.0, 10.0, weight::BOLD).features("'tnum' 1"))
                .color(t.status_info_fg)
                .pin(None, None, Some(6.0), Some(4.0))
                .a11y_hidden(),
        );
    }

    if opening {
        tile = tile.disabled(true).dim(0.70);
    } else {
        let name_for_press = desk.name.clone();
        tile = tile
            .cursor(Cursor::Pointer)
            .hover_fill(t.sidebar_accent)
            .press_fill(t.sidebar_accent)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                open_desk(s, name_for_press.clone(), tx);
            });
    }

    tooltip_with(tile, tooltip_text, TooltipOptions::default().side(Side::Bottom))
}

/// Inline `DeskTree` rendered below the desk tile grid for the active desk (`DeskTree` in `Desks.tsx`).
#[allow(clippy::too_many_arguments)]
fn desk_tree(
    s: &State,
    t: Tok,
    dark: bool,
    desk_id: &str,
    desk_name: &str,
    active_session: Option<&str>,
    by_id: &BTreeMap<&str, &SessionSummary>,
    subs: &BTreeMap<String, Vec<String>>,
) -> Option<El> {
    let sessions = &s.sidebar.store.sessions;
    let archived_non_stream: BTreeSet<&str> = sessions
        .iter()
        .filter(|sess| sess.archived && sess.kind != SessionKind::Stream)
        .map(|sess| sess.id.as_str())
        .collect();

    let loaded_agents = s.sidebar.tree.agents_by_root.get(desk_id);
    let is_loading = s.sidebar.tree.loading_roots.contains(desk_id);

    // Compute live/finished summary counts from `agents_by_root` when loaded, falling back to
    // `s.sidebar.store.sessions` subtrees (e.g. before `list_agents` completes or in scenes).
    let (total_rows, live_streams, live_others, has_any_stream) = if let Some(agents) = loaded_agents
    {
        let visible: Vec<_> = agents
            .iter()
            .filter(|a| {
                !matches!(a.kind, SessionKind::Advisor | SessionKind::System)
                    && (a.kind == SessionKind::Stream
                        || !archived_non_stream.contains(a.id.as_str()))
            })
            .collect();
        let total = visible.len();
        let streams = visible
            .iter()
            .filter(|a| a.kind == SessionKind::Stream && agent_state_is_live(&a.state))
            .count();
        let others = visible
            .iter()
            .filter(|a| a.kind != SessionKind::Stream && agent_state_is_live(&a.state))
            .count();
        let any_stream = visible.iter().any(|a| a.kind == SessionKind::Stream);
        (total, streams, others, any_stream)
    } else {
        let kid_sessions: Vec<&SessionSummary> = subs
            .get(desk_id)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| by_id.get(id.as_str()).copied())
                    .filter(|sess| {
                        !matches!(sess.kind, SessionKind::Advisor | SessionKind::System)
                            && (sess.kind == SessionKind::Stream || !sess.archived)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let total = kid_sessions.len();
        let streams = kid_sessions
            .iter()
            .filter(|sess| {
                sess.kind == SessionKind::Stream
                    && is_session_running(sess, &s.sidebar.store.activities, &s.sidebar.store.pending)
            })
            .count();
        let others = kid_sessions
            .iter()
            .filter(|sess| {
                sess.kind != SessionKind::Stream
                    && is_session_running(sess, &s.sidebar.store.activities, &s.sidebar.store.pending)
            })
            .count();
        let any_stream = kid_sessions
            .iter()
            .any(|sess| sess.kind == SessionKind::Stream);
        (total, streams, others, any_stream)
    };

    if total_rows == 0 && !is_loading {
        return None;
    }

    let n = live_streams + live_others;
    let finished = total_rows.saturating_sub(n);
    let summary = if has_any_stream {
        if live_streams > 0 && live_others > 0 {
            let done_tail = if finished > 0 {
                format!(" · {finished} done")
            } else {
                String::new()
            };
            format!(
                "{live_streams} stream{} · {live_others} subagent{}{done_tail}",
                if live_streams == 1 { "" } else { "s" },
                if live_others == 1 { "" } else { "s" },
            )
        } else if live_streams > 0 {
            let done_tail = if finished > 0 {
                format!(" · {finished} done")
            } else {
                String::new()
            };
            format!(
                "{live_streams} stream{}{done_tail}",
                if live_streams == 1 { "" } else { "s" },
            )
        } else {
            format!("{n} live · {finished} done")
        }
    } else {
        format!("{n} live · {finished} finished")
    };

    let mut tree_col = col()
        .key(format!("sidebar/desks/tree/{desk_id}"))
        .w_full()
        .min_w(0.0);

    if total_rows > 0 {
        let radius_md = (t.radius - 2.0).max(4.0);
        let desk_id_press = desk_id.to_owned();
        let header_btn = row()
            .key(format!("sidebar/desks/tree-header/{desk_id}"))
            .role("button")
            .label(format!("{desk_name} · {summary}"))
            .w_full()
            .h(28.0)
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .pl(8.0)
            .pr(32.0)
            .radius(radius_md)
            .cursor(Cursor::Pointer)
            .hover_fill(t.sidebar_accent)
            .press_fill(t.sidebar_accent)
            .focusable(true)
            .focus_ring(2.0, 0.0, t.sidebar_ring)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                navigate(s, Route::Session(desk_id_press.clone()), tx);
            })
            .child(
                text(desk_name.to_owned())
                    .font(text_xs(weight::SEMIBOLD))
                    .color(t.sidebar_foreground)
                    .truncate()
                    .shrink(),
            )
            .child(
                text(summary)
                    .font(text_xs(weight::NORMAL).features("'tnum' 1"))
                    .color(t.fg_tertiary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );

        let popout_key = format!("sidebar/desks/popout/{desk_id}");
        let header_wrap = col()
            .key(format!("sidebar/desks/tree-header-wrap/{desk_id}"))
            .w_full()
            .min_w(0.0)
            .px(4.0)
            .hover_group()
            .child(header_btn)
            .child(
                sidebar_popout_button(t, &popout_key, desk_id.to_owned())
                    .pin(None, Some(2.0), Some(6.0), None),
            );

        tree_col = tree_col.child(header_wrap);
    }

    if loaded_agents.is_some() || is_loading {
        tree_col = tree_col.child(agent_tree_row(s, t, dark, desk_id));
    } else if let Some(kid_ids) = subs.get(desk_id) {
        let fallback_rows = fallback_desk_sessions(s, t, desk_id, kid_ids, by_id, active_session);
        tree_col = tree_col.child(fallback_rows);
    }

    Some(tree_col)
}

/// Fallback desk stream/subagent list rendered from `s.sidebar.store.sessions` before `list_agents`
/// resolves (or in static scenes where `agents_by_root` is not pre-populated).
fn fallback_desk_sessions(
    s: &State,
    t: Tok,
    desk_id: &str,
    kid_ids: &[String],
    by_id: &BTreeMap<&str, &SessionSummary>,
    active_session: Option<&str>,
) -> El {
    let radius_sm = (t.radius - 4.0).max(4.0);
    let activities = &s.sidebar.store.activities;
    let pending = &s.sidebar.store.pending;

    let mut kids: Vec<&SessionSummary> = kid_ids
        .iter()
        .filter_map(|id| by_id.get(id.as_str()).copied())
        .filter(|sess| {
            !matches!(sess.kind, SessionKind::Advisor | SessionKind::System)
                && (sess.kind == SessionKind::Stream || !sess.archived)
        })
        .collect();

    // Rank: live first, then most recently updated descending.
    kids.sort_by(|a, b| {
        let a_live = is_session_running(a, activities, pending);
        let b_live = is_session_running(b, activities, pending);
        b_live
            .cmp(&a_live)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    let mut list = col()
        .key(format!("sidebar/desks/fallback-list/{desk_id}"))
        .w_full()
        .min_w(0.0)
        .pl(12.0)
        .pr(4.0);

    for sess in kids {
        let is_live = is_session_running(sess, activities, pending);
        let is_active = active_session == Some(sess.id.as_str());
        let is_stream = sess.kind == SessionKind::Stream;
        let label = sess
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .or_else(|| {
                let title = sess.title.trim();
                (!title.is_empty()).then_some(title)
            })
            .unwrap_or(sess.id.as_str());

        let dot_color = if is_live {
            t.status_success_fg
        } else {
            t.fg_tertiary.alpha(0.50)
        };

        let sess_id_press = sess.id.clone();
        let mut r = row()
            .key(format!("sidebar/desks/fallback-row/{}", sess.id))
            .role("button")
            .label(label.to_owned())
            .w_full()
            .h(28.0)
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .px(8.0)
            .radius(radius_sm)
            .fill(if is_active {
                t.sidebar_accent
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(t.sidebar_accent)
            .press_fill(t.sidebar_accent)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, 0.0, t.sidebar_ring)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                navigate(s, Route::Session(sess_id_press.clone()), tx);
            })
            .child(
                el().size(6.0, 6.0)
                    .radius(9999.0)
                    .fill(dot_color)
                    .a11y_hidden(),
            );

        if is_stream {
            let badge_color = stream_color(t, sess.name.as_deref());
            let tag = sess.name.as_deref().unwrap_or("s1");
            r = r.child(
                el().px(4.0)
                    .h(16.0)
                    .radius(4.0)
                    .center()
                    .fill(badge_color.alpha(0.16))
                    .child(
                        text(tag.to_owned())
                            .font(text_px(10.0, 12.0, weight::SEMIBOLD).features("'tnum' 1"))
                            .color(badge_color),
                    ),
            );
        }

        let display_title = if is_stream && !sess.title.trim().is_empty() {
            sess.title.trim()
        } else {
            label
        };

        r = r.child(
            text(display_title.to_owned())
                .font(text_xs(if is_active {
                    weight::MEDIUM
                } else {
                    weight::NORMAL
                }))
                .color(if is_active {
                    t.sidebar_accent_foreground
                } else {
                    t.sidebar_foreground
                })
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .help_when_truncated(display_title.to_owned()),
        );

        list = list.child(r);
    }

    list
}

/// Deterministic mineral accent for a desk stream label (`streamColor` in `lib/session-tree.ts`):
/// `s0` -> `fg_accent`, `sN` -> `chart_1..=chart_8`.
fn stream_color(t: Tok, label: Option<&str>) -> Color {
    let Some(raw) = label.map(str::trim) else {
        return t.chart_1;
    };
    if let Some(rest) = raw.strip_prefix('s') {
        if let Ok(n) = rest.parse::<usize>() {
            if n == 0 {
                return t.fg_accent;
            }
            return match (n - 1) % 8 {
                0 => t.chart_1,
                1 => t.chart_2,
                2 => t.chart_3,
                3 => t.chart_4,
                4 => t.chart_5,
                5 => t.chart_6,
                6 => t.chart_7,
                _ => t.chart_8,
            };
        }
    }
    t.chart_1
}
