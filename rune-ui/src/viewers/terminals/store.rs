//! Terminal list, live owner-terminal registry, and terminal history RPC store.
//!
//! Ports:
//! - `crates/desktop/ui/src/store/terminals.ts`
//! - `crates/desktop/ui/src/lib/liveTerminals.ts`
//! - History RPC actions from `crates/desktop/ui/src/components/cloud/TerminalHistoryViewer.tsx`

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use rune::Tx;

use crate::app::{Route, State};
use crate::bg::wake_keys;
use crate::composer_meta::money::now_ms;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::panes::tiles::open::{open_surface_tile, open_view_from_card};
use crate::panes::{PopoutTarget, TileKind};
use crate::sidebar::create_terminal::{TerminalNode, fresh_shell_id};
use crate::status::{NoticeItem, NoticeKind};
use crate::wire::methods;
use crate::wire::types::{
    MeshStatus, ReadStream, TerminalHistoryReadReq, TerminalInfo, TerminalKind, TerminalListFilter,
    TerminalOpener, TerminalRecord, TerminalState,
};

use super::format::{format_terminal_error, record_display_title};
use super::node_terminal;

/// Default page byte cap for `terminal_history_read` (`TerminalHistoryViewer.tsx:PAGE_LIMIT`).
pub const HISTORY_PAGE_LIMIT: u32 = 32_768;

/// An owner-opened terminal tracked locally and merged with live `terminals_list` entries
/// (`store/terminals.ts:UserTerminal`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserTerminal {
    pub engine: String,
    pub engine_name: String,
    pub shell: String,
    pub name: String,
    pub created_at: u64,
    pub state: String,
    pub cwd: String,
    pub command: String,
    pub secs: u64,
    pub exit_code: Option<i32>,
    pub live: bool,
}

/// Per-terminal docked composer preferences (`store/terminals.ts:TerminalSessionPrefs`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalSessionPrefs {
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub collapsed: bool,
}

/// Canonical `(engine, shell)` key (`store/terminals.ts:terminalKey`).
pub fn terminal_key(engine: &str, shell: &str) -> String {
    format!("{engine}:{shell}")
}

/// Route path for a live owner terminal (`/terminal/<engine>/<shell>`).
pub fn terminal_path(engine: &str, shell: &str) -> String {
    let eng = if engine.trim().is_empty() {
        "local"
    } else {
        engine.trim()
    };
    format!("/terminal/{eng}/{shell}")
}

/// Normalize an engine string (`""` or `"local"` -> mesh `self_id` if known, else `""`).
pub fn canonical_engine(s: &State, engine: &str) -> String {
    let trimmed = engine.trim();
    if trimmed.is_empty() || trimmed == "local" {
        s.pickers
            .mesh
            .as_ref()
            .map(|m| m.self_id.clone())
            .unwrap_or_default()
    } else {
        trimmed.to_owned()
    }
}

/// Return `Some(engine)` only when targeting a remote peer; `None` means the attached local engine.
pub fn remote_engine_arg(s: &State, engine: &str) -> Option<String> {
    let trimmed = engine.trim();
    if trimmed.is_empty() || trimmed == "local" {
        return None;
    }
    if let Some(mesh) = s.pickers.mesh.as_ref()
        && !mesh.self_id.is_empty()
        && mesh.self_id == trimmed
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Resolve a human-readable machine name for `engine` from `s.pickers.mesh`.
pub fn node_display_name(s: &State, engine: &str) -> String {
    let trimmed = engine.trim();
    if let Some(mesh) = s.pickers.mesh.as_ref() {
        if trimmed.is_empty() || trimmed == "local" || trimmed == mesh.self_id {
            return if mesh.self_name.trim().is_empty() {
                "This machine".to_owned()
            } else {
                mesh.self_name.clone()
            };
        }
        if let Some(peer) = mesh.peers.iter().find(|p| p.id == trimmed) {
            return if peer.name.trim().is_empty() {
                peer.id.chars().take(8).collect()
            } else {
                peer.name.clone()
            };
        }
    }
    if trimmed.is_empty() || trimmed == "local" {
        "This machine".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Compute the next default label for a new terminal on `engine_name`
/// (`store/terminals.ts:nextTerminalName`).
pub fn next_terminal_name(engine_name: &str, existing: &[UserTerminal]) -> String {
    let base = if engine_name.trim().is_empty() {
        "Terminal"
    } else {
        engine_name.trim()
    };
    let taken: HashSet<&str> = existing.iter().map(|t| t.name.as_str()).collect();
    if !taken.contains(base) {
        return base.to_owned();
    }
    for n in 2..=999 {
        let candidate = format!("{base} {n}");
        if !taken.contains(candidate.as_str()) {
            return candidate;
        }
    }
    format!("{base} {}", existing.len() + 1)
}

/// Filter `TerminalsList` entries opened by the owner (`lib/liveTerminals.ts:ownerTerminals`).
pub fn owner_terminals(list: &[TerminalInfo]) -> Vec<&TerminalInfo> {
    list.iter()
        .filter(|t| matches!(t.opener, TerminalOpener::Owner))
        .collect()
}

/// Merge locally tracked `user_terminals` with live `terminals_list` entries
/// (`lib/liveTerminals.ts:mergeLiveTerminals`).
pub fn merge_live_terminals(
    local: &[UserTerminal],
    live: &[TerminalInfo],
    mesh: Option<&MeshStatus>,
) -> Vec<UserTerminal> {
    let self_id = mesh.map(|m| m.self_id.as_str()).unwrap_or("");
    let self_name = mesh
        .map(|m| {
            if m.self_name.trim().is_empty() {
                "This machine"
            } else {
                m.self_name.as_str()
            }
        })
        .unwrap_or("This machine");

    let resolve_engine = |eng: &str| -> String {
        let t = eng.trim();
        if t.is_empty() || t == "local" {
            self_id.to_owned()
        } else {
            t.to_owned()
        }
    };
    let resolve_name = |eng: &str| -> String {
        let norm = resolve_engine(eng);
        if norm.is_empty() || norm == self_id {
            return self_name.to_owned();
        }
        if let Some(m) = mesh
            && let Some(p) = m.peers.iter().find(|p| p.id == norm)
            && !p.name.trim().is_empty()
        {
            return p.name.clone();
        }
        norm
    };

    let mut live_by_key: BTreeMap<String, &TerminalInfo> = BTreeMap::new();
    for info in owner_terminals(live) {
        let key = terminal_key(&resolve_engine(&info.engine), &info.id);
        live_by_key.insert(key, info);
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<UserTerminal> = Vec::new();

    for local_t in local {
        let eng = resolve_engine(&local_t.engine);
        let key = terminal_key(&eng, &local_t.shell);
        seen.insert(key.clone());
        if let Some(info) = live_by_key.get(&key) {
            out.push(UserTerminal {
                engine: eng.clone(),
                engine_name: resolve_name(&eng),
                shell: local_t.shell.clone(),
                name: info
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .unwrap_or(&local_t.name)
                    .to_owned(),
                created_at: local_t.created_at,
                state: info.state.clone(),
                cwd: info.cwd.clone(),
                command: info.command.clone(),
                secs: info.secs,
                exit_code: info.exit_code,
                live: true,
            });
        } else {
            let mut copy = local_t.clone();
            copy.engine = eng.clone();
            copy.engine_name = resolve_name(&eng);
            copy.live = false;
            if copy.state.is_empty() {
                copy.state = "closed".to_owned();
            }
            out.push(copy);
        }
    }

    for info in owner_terminals(live) {
        let eng = resolve_engine(&info.engine);
        let key = terminal_key(&eng, &info.id);
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        let eng_name = resolve_name(&eng);
        let name = info
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{eng_name} · {}", info.id));
        out.push(UserTerminal {
            engine: eng,
            engine_name: eng_name,
            shell: info.id.clone(),
            name,
            created_at: 0,
            state: info.state.clone(),
            cwd: info.cwd.clone(),
            command: info.command.clone(),
            secs: info.secs,
            exit_code: info.exit_code,
            live: true,
        });
    }

    out
}

/// Whether ending a live terminal should prompt for confirmation (`lib/liveTerminals.ts:endNeedsConfirm`).
pub fn end_needs_confirm(terminal: &UserTerminal, live: &[TerminalInfo]) -> bool {
    if terminal.live && terminal.state == "running" {
        return true;
    }
    live.iter().any(|info| {
        matches!(info.opener, TerminalOpener::Owner)
            && info.id == terminal.shell
            && (info.engine == terminal.engine || terminal.engine.is_empty() || info.engine.is_empty())
            && info.state == "running"
    })
}

/// Emit a status-bar notice using the shared status store.
pub fn notify(s: &mut State, kind: NoticeKind, text: impl Into<String>) {
    crate::status::store::push_notice(
        s,
        NoticeItem {
            id: String::new(),
            kind,
            text: text.into(),
            detail: None,
            created_ms: 0,
            expires_ms: None,
            action_label: None,
            cancel_label: None,
        },
    );
}

/// Refresh both live terminals (`terminals_list`) and recorded terminal history
/// (`terminal_history_list`).
///
/// Frozen seam signature kept verbatim.
pub fn refresh(s: &mut State) {
    s.viewers.terminals.list_loading = true;
    s.viewers.terminals.list_error = None;
    refresh_live_only(s);
    refresh_history_only(s);
}

fn query_supported(s: &State, methods: &[&str]) -> bool {
    let disc = s.rpc.discovery();
    if matches!(
        disc.phase,
        crate::rpc::DiscoveryPhase::Connecting | crate::rpc::DiscoveryPhase::Discovering
    ) && disc.document.is_none()
    {
        return true;
    }
    s.rpc.supports_query(methods)
}

/// Refresh live terminals via `terminals_list`.
pub fn refresh_live_only(s: &mut State) {
    if !query_supported(s, &["terminals_list"]) {
        s.viewers.terminals.list_loading = false;
        s.viewers.terminals.list_loaded = true;
        return;
    }
    s.rpc.call::<methods::TerminalsList>((None,), |s, res, _tx| {
        s.viewers.terminals.list_loading = false;
        s.viewers.terminals.list_loaded = true;
        match res {
            Ok(list) => {
                s.viewers.terminals.live_terminals = list;
                s.viewers.terminals.list_error = None;
            }
            Err(err) => {
                s.viewers.terminals.list_error = Some(err.message);
            }
        }
    });
}

/// Refresh persisted terminal history via `terminal_history_list`.
pub fn refresh_history_only(s: &mut State) {
    if !query_supported(s, &["terminal_history_list"]) {
        s.viewers.terminals.history_list_loading = false;
        s.viewers.terminals.history_list_loaded = true;
        return;
    }
    s.viewers.terminals.history_list_loading = true;
    let filter = TerminalListFilter {
        limit: Some(100),
        ..TerminalListFilter::default()
    };
    s.rpc
        .call::<methods::TerminalHistoryList>((filter,), |s, res, _tx| {
            s.viewers.terminals.history_list_loading = false;
            s.viewers.terminals.history_list_loaded = true;
            match res {
                Ok(page) => {
                    s.viewers.terminals.history_records = page.records;
                    s.viewers.terminals.history_list_error = None;
                }
                Err(err) => {
                    s.viewers.terminals.history_list_error = Some(err.message);
                }
            }
        });
}

/// Launch a fresh owner terminal on `node` via `engine_shell`, register it locally, and open it.
pub fn create_user_terminal(
    s: &mut State,
    node: &TerminalNode,
    host: &ViewHost,
    tx: &mut Tx,
) {
    if !node.reachable {
        return;
    }
    if s.viewers.terminals.launch_pending_node.is_some() {
        return;
    }

    let node_key = node.key_id.clone();
    let node_name = node.name.clone();
    let node_id = node.id.clone();
    let remote_engine = if node.is_local {
        None
    } else {
        Some(node.id.clone())
    };
    let shell_id = fresh_shell_id();
    let host_clone = host.clone();

    s.viewers.terminals.launch_pending_node = Some(node_key);
    s.viewers.terminals.launch_error = None;

    s.rpc.call::<methods::EngineShell>(
        (remote_engine, Some(shell_id.clone()), Some(30), Some(100)),
        move |s, res, tx| {
            s.viewers.terminals.launch_pending_node = None;
            match res {
                Ok(opened) => {
                    let eff_engine = if opened.engine.trim().is_empty() {
                        if node_id.is_empty() {
                            "local".to_owned()
                        } else {
                            node_id.clone()
                        }
                    } else {
                        opened.engine.clone()
                    };
                    let eff_shell = if opened.shell.trim().is_empty() {
                        shell_id.clone()
                    } else {
                        opened.shell.clone()
                    };
                    let name = next_terminal_name(&node_name, &s.viewers.terminals.user_terminals);
                    let entry = UserTerminal {
                        engine: eff_engine.clone(),
                        engine_name: node_name.clone(),
                        shell: eff_shell.clone(),
                        name: name.clone(),
                        created_at: now_ms(),
                        state: "running".to_owned(),
                        cwd: String::new(),
                        command: String::new(),
                        secs: 0,
                        exit_code: None,
                        live: true,
                    };
                    let key = terminal_key(&eff_engine, &eff_shell);
                    s.viewers
                        .terminals
                        .user_terminals
                        .retain(|t| terminal_key(&t.engine, &t.shell) != key);
                    s.viewers.terminals.user_terminals.insert(0, entry);
                    refresh_live_only(s);

                    let path = terminal_path(&eff_engine, &eff_shell);
                    navigate_in_host(s, &host_clone, &path, tx);
                }
                Err(err) => {
                    let msg = format_terminal_error(Some(err.code), &err.message, &node_name);
                    s.viewers.terminals.launch_error = Some(msg.clone());
                    notify(s, NoticeKind::Error, msg);
                }
            }
        },
    );
    tx.instant();
}

/// Open a live terminal route in a secondary pop-out window (creating a `TileKind::View` tile).
pub fn popout_terminal(s: &mut State, terminal: &UserTerminal, host: &ViewHost, tx: &mut Tx) {
    let path = terminal_path(&terminal.engine, &terminal.shell);
    let host_session = host.host_session().unwrap_or("");
    let tile_id = open_view_from_card(s, &path, Some(&terminal.name), host_session, tx);
    crate::panes::lib_popout::open_popout(s, PopoutTarget::Tile(tile_id), tx);
}

/// Request closing an owner terminal; opens confirmation modal if the shell is still running.
pub fn request_end_terminal(s: &mut State, terminal: UserTerminal, tx: &mut Tx) {
    if end_needs_confirm(&terminal, &s.viewers.terminals.live_terminals) {
        s.viewers.terminals.confirm_end = Some(terminal);
        tx.instant();
    } else {
        end_live_terminal(s, &terminal, tx);
    }
}

/// Immediately close an owner terminal via `shell_close`, detach its stream, and remove it.
pub fn end_live_terminal(s: &mut State, terminal: &UserTerminal, tx: &mut Tx) {
    let key = terminal_key(&terminal.engine, &terminal.shell);
    if !s.viewers.terminals.ending_keys.insert(key.clone()) {
        return;
    }
    s.viewers.terminals.confirm_end = None;

    let remote_engine = remote_engine_arg(s, &terminal.engine);
    let shell = terminal.shell.clone();
    let engine = terminal.engine.clone();
    let term_name = terminal.name.clone();

    node_terminal::detach_node_terminal(s, &engine, &shell);

    s.rpc
        .call::<methods::ShellClose>((shell.clone(), remote_engine), move |s, res, _tx| {
            s.viewers.terminals.ending_keys.remove(&key);
            s.viewers
                .terminals
                .user_terminals
                .retain(|t| !(t.shell == shell && t.engine == engine));
            s.viewers
                .terminals
                .live_terminals
                .retain(|t| !(t.id == shell && (t.engine == engine || engine.is_empty())));
            match res {
                Ok(()) => {
                    notify(s, NoticeKind::Info, format!("Closed terminal {term_name}"));
                    refresh_live_only(s);
                }
                Err(err) => {
                    // Treat "not found" as already closed; surface other failures cleanly.
                    if err.code != -32004 && !err.message.to_ascii_lowercase().contains("not found")
                    {
                        notify(
                            s,
                            NoticeKind::Error,
                            format!("Failed to close {term_name}: {}", err.message),
                        );
                    }
                    refresh_live_only(s);
                }
            }
        });
    tx.instant();
}

/// Load a terminal history record + initial transcript page + commands + timeline events.
pub fn fetch_history_all(s: &mut State, record_id: &str) {
    let id = record_id.to_owned();
    let supported = query_supported(s, &["terminal_history_get"]);
    let entry = s
        .viewers
        .terminals
        .history_open
        .entry(id.clone())
        .or_default();
    entry.loading = true;
    entry.error = None;
    entry.now_ms = now_ms() as i64;

    if !supported {
        entry.loading = false;
        entry.error = Some("This engine does not support terminal history.".to_owned());
        return;
    }

    let id_get = id.clone();
    s.rpc
        .call::<methods::TerminalHistoryGet>((id.clone(),), move |s, res, tx| {
            let mut is_running = false;
            if let Some(st) = s.viewers.terminals.history_open.get_mut(&id_get) {
                st.loading = false;
                match res {
                    Ok(rec) => {
                        is_running = rec.state == TerminalState::Running;
                        st.record = Some(rec.clone());
                        st.error = None;
                        // Keep summary list in sync if already loaded.
                        if let Some(slot) = s
                            .viewers
                            .terminals
                            .history_records
                            .iter_mut()
                            .find(|r| r.id == rec.id)
                        {
                            *slot = rec;
                        }
                    }
                    Err(err) => {
                        st.error = Some(err.message);
                    }
                }
            }
            if is_running {
                tx.wake_after_key(wake_keys::TERMINAL_POLL, Duration::from_secs(1));
            }
        });

    fetch_history_read(s, &id);
    fetch_history_commands(s, &id);
    fetch_history_events(s, &id);
}

/// Fetch one transcript page for `record_id` using its active `stream`, `offset`, `command_filter`,
/// and `grep_applied`.
pub fn fetch_history_read(s: &mut State, record_id: &str) {
    let (stream, offset, command_seq, grep) = {
        let entry = s
            .viewers
            .terminals
            .history_open
            .entry(record_id.to_owned())
            .or_default();
        entry.read_loading = true;
        entry.read_error = None;
        let grep = {
            let trimmed = entry.grep_applied.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        };
        (entry.stream, entry.offset, entry.command_filter, grep)
    };

    if !query_supported(s, &["terminal_history_read"]) {
        if let Some(st) = s.viewers.terminals.history_open.get_mut(record_id) {
            st.read_loading = false;
            st.read_error = Some("This engine does not support terminal_history_read.".to_owned());
        }
        return;
    }

    let req = TerminalHistoryReadReq {
        agent_scope: None,
        command_seq,
        grep,
        id: record_id.to_owned(),
        limit: Some(HISTORY_PAGE_LIMIT),
        offset,
        stream: Some(stream),
    };
    let rid = record_id.to_owned();
    s.rpc
        .call::<methods::TerminalHistoryRead>((req,), move |s, res, _tx| {
            if let Some(st) = s.viewers.terminals.history_open.get_mut(&rid) {
                st.read_loading = false;
                match res {
                    Ok(page) => {
                        st.transcript_text = page.text.clone();
                        st.read_page = Some(page);
                        st.read_error = None;
                    }
                    Err(err) => {
                        st.read_error = Some(err.message);
                    }
                }
            }
        });
}

/// Fetch segmented OSC 133 commands for `record_id`.
pub fn fetch_history_commands(s: &mut State, record_id: &str) {
    {
        let entry = s
            .viewers
            .terminals
            .history_open
            .entry(record_id.to_owned())
            .or_default();
        entry.commands_loading = true;
        entry.commands_error = None;
    }
    if !query_supported(s, &["terminal_history_commands"]) {
        if let Some(st) = s.viewers.terminals.history_open.get_mut(record_id) {
            st.commands_loading = false;
        }
        return;
    }
    let rid = record_id.to_owned();
    s.rpc
        .call::<methods::TerminalHistoryCommands>((rid.clone(),), move |s, res, _tx| {
            if let Some(st) = s.viewers.terminals.history_open.get_mut(&rid) {
                st.commands_loading = false;
                match res {
                    Ok(cmds) => {
                        st.commands = cmds;
                        st.commands_error = None;
                    }
                    Err(err) => {
                        st.commands_error = Some(err.message);
                    }
                }
            }
        });
}

/// Fetch chronological input/cwd/resize/mark/exit events for `record_id`.
pub fn fetch_history_events(s: &mut State, record_id: &str) {
    {
        let entry = s
            .viewers
            .terminals
            .history_open
            .entry(record_id.to_owned())
            .or_default();
        entry.events_loading = true;
        entry.events_error = None;
    }
    if !query_supported(s, &["terminal_history_events"]) {
        if let Some(st) = s.viewers.terminals.history_open.get_mut(record_id) {
            st.events_loading = false;
        }
        return;
    }
    let rid = record_id.to_owned();
    s.rpc.call::<methods::TerminalHistoryEvents>(
        (rid.clone(), Some(0), Some(1_000), None),
        move |s, res, _tx| {
            if let Some(st) = s.viewers.terminals.history_open.get_mut(&rid) {
                st.events_loading = false;
                match res {
                    Ok(resp) => {
                        st.events = resp.events;
                        st.events_remote_offline = resp.partial_remote_offline;
                        st.events_error = None;
                    }
                    Err(err) => {
                        st.events_error = Some(err.message);
                    }
                }
            }
        },
    );
}

/// Toggle pin status of a history record via `terminal_history_pin`.
pub fn toggle_history_pin(s: &mut State, record_id: &str, pinned: bool, tx: &mut Tx) {
    if let Some(st) = s.viewers.terminals.history_open.get_mut(record_id) {
        if st.pin_busy {
            return;
        }
        st.pin_busy = true;
    }
    let rid = record_id.to_owned();
    s.rpc
        .call::<methods::TerminalHistoryPin>((rid.clone(), pinned), move |s, res, _tx| {
            if let Some(st) = s.viewers.terminals.history_open.get_mut(&rid) {
                st.pin_busy = false;
            }
            match res {
                Ok(updated) => {
                    if let Some(st) = s.viewers.terminals.history_open.get_mut(&rid) {
                        st.record = Some(updated.clone());
                    }
                    if let Some(slot) = s
                        .viewers
                        .terminals
                        .history_records
                        .iter_mut()
                        .find(|r| r.id == updated.id)
                    {
                        *slot = updated;
                    }
                    notify(
                        s,
                        NoticeKind::Done,
                        if pinned {
                            "Pinned terminal record"
                        } else {
                            "Unpinned terminal record"
                        },
                    );
                }
                Err(err) => {
                    notify(s, NoticeKind::Error, err.message);
                }
            }
        });
    tx.instant();
}

/// Delete a terminal history record via `terminal_history_delete`.
pub fn delete_history_record(
    s: &mut State,
    record_id: &str,
    host: &ViewHost,
    navigate_back: bool,
    tx: &mut Tx,
) {
    if let Some(st) = s.viewers.terminals.history_open.get_mut(record_id) {
        if st.delete_busy {
            return;
        }
        st.delete_busy = true;
    }
    let rid = record_id.to_owned();
    let host_clone = host.clone();
    s.rpc
        .call::<methods::TerminalHistoryDelete>((rid.clone(),), move |s, res, tx| {
            if let Some(st) = s.viewers.terminals.history_open.get_mut(&rid) {
                st.delete_busy = false;
            }
            match res {
                Ok(_) => {
                    s.viewers.terminals.history_open.remove(&rid);
                    s.viewers
                        .terminals
                        .history_records
                        .retain(|r| r.id != rid);
                    notify(s, NoticeKind::Info, "Deleted terminal history record");
                    if navigate_back {
                        navigate_in_host(s, &host_clone, "/terminals", tx);
                    }
                }
                Err(err) => {
                    notify(s, NoticeKind::Error, err.message);
                }
            }
        });
    tx.instant();
}

/// True when a [`TerminalRecord`] still has a live interactive terminal we can jump to
/// (`TerminalHistoryViewer.tsx:canJumpLive`).
pub fn can_jump_live(record: &TerminalRecord) -> bool {
    record.state == TerminalState::Running
        && record
            .job_id
            .as_deref()
            .is_some_and(|j| !j.trim().is_empty())
        && matches!(record.kind, TerminalKind::OwnerPty | TerminalKind::AgentPty)
}

/// Navigate from a running [`TerminalRecord`] to its live terminal view or agent PTY tile.
pub fn jump_to_live_terminal(
    s: &mut State,
    record: &TerminalRecord,
    host: &ViewHost,
    tx: &mut Tx,
) {
    let Some(job_id) = record.job_id.as_deref().filter(|j| !j.trim().is_empty()) else {
        return;
    };
    match record.kind {
        TerminalKind::OwnerPty => {
            let path = terminal_path(&record.engine, job_id);
            navigate_in_host(s, host, &path, tx);
        }
        TerminalKind::AgentPty => {
            let title = record_display_title(record);
            if let Some(session_id) = record.session_id.as_deref().filter(|id| !id.is_empty()) {
                let pty_key = format!("{session_id}/{job_id}");
                let _ = open_surface_tile(
                    s,
                    TileKind::Terminals,
                    session_id,
                    Some(&pty_key),
                    &title,
                    serde_json::json!({
                        "pty_id": pty_key,
                        "session": session_id,
                        "job": job_id,
                        "engine": record.engine,
                        "title": title,
                    }),
                    None,
                    tx,
                );
                if matches!(host, ViewHost::FullWindow) {
                    crate::app::navigate(s, Route::Session(session_id.to_owned()), tx);
                }
            }
        }
        TerminalKind::ShellJob => {}
    }
}

/// Set transcript stream (`ReadStream::Plain` vs `ReadStream::Raw`) and reload the page.
pub fn set_history_stream(s: &mut State, record_id: &str, stream: ReadStream) {
    let changed = {
        let entry = s
            .viewers
            .terminals
            .history_open
            .entry(record_id.to_owned())
            .or_default();
        if entry.stream == stream {
            false
        } else {
            entry.stream = stream;
            entry.offset = None;
            true
        }
    };
    if changed {
        fetch_history_read(s, record_id);
    }
}
