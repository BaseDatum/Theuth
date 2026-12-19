//! Live interactive terminal view (`/terminal/:engine/:shell`) and PTY tile (`TileKind::Terminals`).
//!
//! Ports `crates/desktop/ui/src/components/cloud/NodeTerminal.tsx` and the live PTY mode of
//! `crates/desktop/ui/src/components/chat/TerminalViewer.tsx`, reusing SEAM T (`crate::term`).

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use rune::{Cx, El, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::bg::wake_keys;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::panes::lib_popout::is_popout_window;
use crate::status::NoticeKind;
use crate::term::{Term, TermInput, TermViewOpts, term_view};
use crate::theme::{dark as dark_theme, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::methods;
use crate::wire::types::{JobExit, PtyChunk};

use super::format::{exit_text, format_terminal_error};
use super::store;
use super::terminal_composer;

const DEFAULT_ROWS: u16 = 30;
const DEFAULT_COLS: u16 = 100;
const MIN_PTY_ROWS: u16 = 2;
const MAX_PTY_ROWS: u16 = 200;
const MIN_PTY_COLS: u16 = 10;
const MAX_PTY_COLS: u16 = 400;
const REFIT_MS: u64 = 64;

fn clamp_pty_size(rows: u16, cols: u16) -> (u16, u16) {
    (
        rows.clamp(MIN_PTY_ROWS, MAX_PTY_ROWS),
        cols.clamp(MIN_PTY_COLS, MAX_PTY_COLS),
    )
}

/// Thread-safe O(1)-clone wrapper around SEAM T [`Term`].
pub struct LiveTermHandle(Arc<Mutex<Term>>);

impl Clone for LiveTermHandle {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl fmt::Debug for LiveTermHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.try_lock() {
            Ok(term) => {
                let (rows, cols) = term.size();
                f.debug_struct("LiveTermHandle")
                    .field("rows", &rows)
                    .field("cols", &cols)
                    .field("generation", &term.generation())
                    .finish()
            }
            Err(_) => f.write_str("LiveTermHandle(<locked>)"),
        }
    }
}

impl LiveTermHandle {
    pub fn new(rows: u16, cols: u16) -> Self {
        let (r, c) = clamp_pty_size(rows, cols);
        Self(Arc::new(Mutex::new(Term::new(r, c))))
    }

    pub fn with_term<R>(&self, f: impl FnOnce(&Term) -> R) -> R {
        let guard = match self.0.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        f(&guard)
    }

    pub fn with_term_mut<R>(&self, f: impl FnOnce(&mut Term) -> R) -> R {
        let mut guard = match self.0.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        f(&mut guard)
    }

    pub fn reset(&self, rows: u16, cols: u16, bytes: &[u8]) {
        let (r, c) = clamp_pty_size(rows, cols);
        self.with_term_mut(|term| {
            *term = Term::new(r, c);
            if !bytes.is_empty() {
                term.feed(bytes);
            }
        });
    }

    pub fn feed(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.with_term_mut(|term| term.feed(bytes));
    }

    pub fn resize(&self, rows: u16, cols: u16) {
        let (r, c) = clamp_pty_size(rows, cols);
        self.with_term_mut(|term| {
            if term.size() != (r, c) {
                term.resize(r, c);
            }
        });
    }

    pub fn clear_screen(&self) {
        let (r, c) = self.size();
        self.reset(r, c, b"");
    }

    pub fn size(&self) -> (u16, u16) {
        self.with_term(Term::size)
    }

    pub fn title(&self) -> Option<String> {
        self.with_term(|t| t.title().map(str::to_owned))
    }
}

/// Kind of live stream behind a [`LiveTerminalEntry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveTarget {
    /// Owner node shell (`subscribe_shell` / `shell_input` / `shell_resize` / `shell_close`).
    NodeShell { engine: String, shell: String },
    /// Agent job PTY (`subscribe_pty` / `pty_input` / `pty_resize` / `cancel_job`).
    AgentPty {
        session: String,
        job: String,
        engine: Option<String>,
    },
}

/// Live terminal emulator & subscription state for one open node shell or PTY tile.
#[derive(Clone, Debug)]
pub struct LiveTerminalEntry {
    pub key: String,
    pub target: LiveTarget,
    pub term: LiveTermHandle,
    pub sub_handle: Option<u64>,
    pub focused: bool,
    pub connected: bool,
    pub ended: bool,
    pub exit: Option<JobExit>,
    pub disconnected_reason: Option<String>,
    pub cwd: Option<String>,
    pub last_sent_size: Option<(u16, u16)>,
    pub pending_resize: Option<(u16, u16, u64)>,
}

impl LiveTerminalEntry {
    fn new(key: String, target: LiveTarget) -> Self {
        Self {
            key,
            target,
            term: LiveTermHandle::new(DEFAULT_ROWS, DEFAULT_COLS),
            sub_handle: None,
            focused: true,
            connected: false,
            ended: false,
            exit: None,
            disconnected_reason: None,
            cwd: None,
            last_sent_size: Some((DEFAULT_ROWS, DEFAULT_COLS)),
            pending_resize: None,
        }
    }
}

/// Ensure a live owner node terminal (`/terminal/:engine/:shell`) is subscribed and ready.
pub fn ensure_node_terminal(s: &mut State, engine: &str, shell: &str, tx: &mut Tx) {
    let key = store::terminal_key(engine, shell);
    let needs_sub = match s.viewers.terminals.live_nodes.get(&key) {
        Some(entry) => entry.sub_handle.is_none() && !entry.ended,
        None => true,
    };
    if !needs_sub {
        return;
    }

    let (rows, cols) = s
        .viewers
        .terminals
        .live_nodes
        .get(&key)
        .map(|e| e.term.size())
        .unwrap_or((DEFAULT_ROWS, DEFAULT_COLS));
    let remote_engine = store::remote_engine_arg(s, engine);

    let entry = s
        .viewers
        .terminals
        .live_nodes
        .entry(key.clone())
        .or_insert_with(|| {
            LiveTerminalEntry::new(
                key.clone(),
                LiveTarget::NodeShell {
                    engine: engine.to_owned(),
                    shell: shell.to_owned(),
                },
            )
        });
    entry.disconnected_reason = None;
    entry.ended = false;
    entry.exit = None;
    entry.last_sent_size = Some((rows, cols));

    let params = match &remote_engine {
        Some(eng) => serde_json::json!([shell, rows, cols, eng]),
        None => serde_json::json!([shell, rows, cols]),
    };

    let key_cb = key.clone();
    let handle = s.rpc.subscribe_stream(
        "subscribe_shell",
        params,
        "unsubscribe_shell",
        move |s, item, tx| {
            on_stream_item(s, &key_cb, &item, tx);
        },
    );

    if let Some(entry) = s.viewers.terminals.live_nodes.get_mut(&key) {
        entry.sub_handle = Some(handle);
        entry.connected = true;
    }
    s.viewers
        .terminals
        .active_stream_handles
        .insert(key.clone(), handle);

    // Fetch current working directory for header metadata.
    let key_cwd = key.clone();
    if s.rpc.supports_query(&["shell_cwd"]) {
        s.rpc.call::<methods::ShellCwd>(
            (shell.to_owned(), remote_engine),
            move |s, res, _tx| {
                if let Ok(Some(cwd)) = res
                    && let Some(e) = s.viewers.terminals.live_nodes.get_mut(&key_cwd)
                {
                    e.cwd = Some(cwd);
                }
            },
        );
    }

    tx.instant();
}

/// Ensure a live PTY tile (`pty_id` = `"session/job"` or `"engine:shell"`) is subscribed.
pub fn ensure_pty_tile(s: &mut State, pty_id: &str, tx: &mut Tx) {
    let target = parse_pty_target(s, pty_id);
    match target {
        LiveTarget::NodeShell { engine, shell } => {
            ensure_node_terminal(s, &engine, &shell, tx);
        }
        LiveTarget::AgentPty {
            session,
            job,
            engine,
        } => {
            let key = format!("pty:{session}/{job}");
            let needs_sub = match s.viewers.terminals.live_nodes.get(&key) {
                Some(entry) => entry.sub_handle.is_none() && !entry.ended,
                None => true,
            };
            if !needs_sub {
                return;
            }
            let (rows, cols) = s
                .viewers
                .terminals
                .live_nodes
                .get(&key)
                .map(|e| e.term.size())
                .unwrap_or((DEFAULT_ROWS, DEFAULT_COLS));

            let entry = s
                .viewers
                .terminals
                .live_nodes
                .entry(key.clone())
                .or_insert_with(|| {
                    LiveTerminalEntry::new(
                        key.clone(),
                        LiveTarget::AgentPty {
                            session: session.clone(),
                            job: job.clone(),
                            engine: engine.clone(),
                        },
                    )
                });
            entry.disconnected_reason = None;
            entry.ended = false;
            entry.exit = None;
            entry.last_sent_size = Some((rows, cols));

            let params = match &engine {
                Some(eng) if !eng.is_empty() => serde_json::json!([session, job, rows, cols, eng]),
                _ => serde_json::json!([session, job, rows, cols]),
            };
            let key_cb = key.clone();
            let handle = s.rpc.subscribe_stream(
                "subscribe_pty",
                params,
                "unsubscribe_pty",
                move |s, item, tx| {
                    on_stream_item(s, &key_cb, &item, tx);
                },
            );
            if let Some(entry) = s.viewers.terminals.live_nodes.get_mut(&key) {
                entry.sub_handle = Some(handle);
                entry.connected = true;
            }
            s.viewers
                .terminals
                .active_stream_handles
                .insert(key, handle);
            tx.instant();
        }
    }
}

/// Resolve a `pty_id` string into a [`LiveTarget`].
fn parse_pty_target(s: &State, pty_id: &str) -> LiveTarget {
    let trimmed = pty_id.trim();
    if let Some((session, job)) = trimmed.split_once('/') {
        let engine = s
            .panes
            .tiles
            .values()
            .find(|t| {
                t.props.get("pty_id").and_then(|v| v.as_str()) == Some(trimmed)
                    || (t.props.get("session").and_then(|v| v.as_str()) == Some(session)
                        && t.props.get("job").and_then(|v| v.as_str()) == Some(job))
            })
            .and_then(|t| t.props.get("engine").and_then(|v| v.as_str()))
            .filter(|e| !e.is_empty())
            .map(str::to_owned);
        return LiveTarget::AgentPty {
            session: session.to_owned(),
            job: job.to_owned(),
            engine,
        };
    }
    if let Some((engine, shell)) = trimmed.split_once(':') {
        return LiveTarget::NodeShell {
            engine: engine.to_owned(),
            shell: shell.to_owned(),
        };
    }
    // Check tile metadata for an explicit session/job pair.
    if let Some(tile) = s
        .panes
        .tiles
        .values()
        .find(|t| t.props.get("pty_id").and_then(|v| v.as_str()) == Some(trimmed))
        && let (Some(sess), Some(job)) = (
            tile.props.get("session").and_then(|v| v.as_str()),
            tile.props.get("job").and_then(|v| v.as_str()),
        )
    {
        return LiveTarget::AgentPty {
            session: sess.to_owned(),
            job: job.to_owned(),
            engine: tile
                .props
                .get("engine")
                .and_then(|v| v.as_str())
                .filter(|e| !e.is_empty())
                .map(str::to_owned),
        };
    }
    LiveTarget::NodeShell {
        engine: String::new(),
        shell: trimmed.to_owned(),
    }
}

/// Detach a node shell subscription cleanly when closing or unmounting.
pub fn detach_node_terminal(s: &mut State, engine: &str, shell: &str) {
    let key = store::terminal_key(engine, shell);
    detach_by_key(s, &key);
}

fn detach_by_key(s: &mut State, key: &str) {
    let handle = s
        .viewers
        .terminals
        .live_nodes
        .get_mut(key)
        .and_then(|e| {
            e.pending_resize = None;
            e.connected = false;
            e.sub_handle.take()
        });
    s.viewers.terminals.active_stream_handles.remove(key);
    if let Some(h) = handle {
        s.rpc.unsubscribe_stream(h);
    }
}

/// Decode base64 PTY payload bytes safely.
fn decode_b64(data: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .unwrap_or_default()
}

/// Handle incoming `subscribe_shell` / `subscribe_pty` stream items (`PtyChunk` or disconnect).
fn on_stream_item(s: &mut State, key: &str, item: &serde_json::Value, _tx: &mut Tx) {
    // Handle transport/peer disconnection envelope `{ "type": "disconnected", "reason": ... }`.
    if item.get("type").and_then(|v| v.as_str()) == Some("disconnected") {
        let reason = item
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("Disconnected from terminal.")
            .to_owned();
        let handle = s
            .viewers
            .terminals
            .live_nodes
            .get_mut(key)
            .and_then(|e| {
                e.connected = false;
                e.disconnected_reason = Some(reason);
                e.pending_resize = None;
                e.sub_handle.take()
            });
        s.viewers.terminals.active_stream_handles.remove(key);
        if let Some(h) = handle {
            s.rpc.unsubscribe_stream(h);
        }
        return;
    }

    let Ok(chunk) = serde_json::from_value::<PtyChunk>(item.clone()) else {
        return;
    };

    match chunk {
        PtyChunk::Reset { rows, cols, data } => {
            let bytes = decode_b64(&data);
            if let Some(entry) = s.viewers.terminals.live_nodes.get_mut(key) {
                let (r, c) = clamp_pty_size(rows, cols);
                entry.term.reset(r, c, &bytes);
                entry.connected = true;
                entry.disconnected_reason = None;
                entry.last_sent_size = Some((r, c));
            }
        }
        PtyChunk::Data { data } => {
            let bytes = decode_b64(&data);
            if let Some(entry) = s.viewers.terminals.live_nodes.get_mut(key) {
                entry.term.feed(&bytes);
                entry.connected = true;
            }
        }
        PtyChunk::Exit { exit } => {
            let handle = s
                .viewers
                .terminals
                .live_nodes
                .get_mut(key)
                .and_then(|e| {
                    e.ended = true;
                    e.exit = Some(exit);
                    e.connected = false;
                    e.pending_resize = None;
                    e.sub_handle.take()
                });
            s.viewers.terminals.active_stream_handles.remove(key);
            if let Some(h) = handle {
                s.rpc.unsubscribe_stream(h);
            }
            store::refresh_live_only(s);
        }
    }
}

/// Send raw UTF-8/byte input to an owner shell via `shell_input`.
pub fn send_shell_bytes(s: &mut State, engine: &str, shell: &str, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let text_str = String::from_utf8_lossy(bytes).into_owned();
    let remote = store::remote_engine_arg(s, engine);
    s.rpc.call::<methods::ShellInput>(
        (shell.to_owned(), Some(text_str), None, remote),
        |_s, _res, _tx| {},
    );
}

/// Send raw bytes to a PTY tile resolved by `pty_id`.
pub fn send_pty_bytes(s: &mut State, pty_id: &str, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    match parse_pty_target(s, pty_id) {
        LiveTarget::NodeShell { engine, shell } => send_shell_bytes(s, &engine, &shell, bytes),
        LiveTarget::AgentPty {
            session,
            job,
            engine,
        } => {
            let text_str = String::from_utf8_lossy(bytes).into_owned();
            s.rpc.call::<methods::PtyInput>(
                (session, job, Some(text_str), None, engine),
                |_s, _res, _tx| {},
            );
        }
    }
}

/// Handle `TermInput` emitted by SEAM T (`crate::term::term_view`).
fn handle_term_input(s: &mut State, key: &str, input: TermInput, tx: &mut Tx) {
    match input {
        TermInput::Bytes(bytes) => {
            if bytes.is_empty() {
                return;
            }
            let target = s
                .viewers
                .terminals
                .live_nodes
                .get(key)
                .filter(|e| !e.ended && e.disconnected_reason.is_none())
                .map(|e| e.target.clone());
            let Some(target) = target else {
                return;
            };
            match target {
                LiveTarget::NodeShell { engine, shell } => {
                    send_shell_bytes(s, &engine, &shell, &bytes);
                }
                LiveTarget::AgentPty {
                    session,
                    job,
                    engine,
                } => {
                    let text_str = String::from_utf8_lossy(&bytes).into_owned();
                    s.rpc.call::<methods::PtyInput>(
                        (session, job, Some(text_str), None, engine),
                        |_s, _res, _tx| {},
                    );
                }
            }
        }
        TermInput::Resize { rows, cols } => {
            let (r, c) = clamp_pty_size(rows, cols);
            let now = now_ms();
            let mut should_wake = false;
            if let Some(entry) = s.viewers.terminals.live_nodes.get_mut(key) {
                entry.term.resize(r, c);
                if !entry.ended && entry.disconnected_reason.is_none() {
                    if entry.last_sent_size == Some((r, c)) {
                        entry.pending_resize = None;
                    } else {
                        entry.pending_resize = Some((r, c, now.saturating_add(REFIT_MS)));
                        should_wake = true;
                    }
                }
            }
            if should_wake {
                tx.wake_after_key(wake_keys::TERMINAL_POLL, Duration::from_millis(REFIT_MS));
            }
        }
        TermInput::Focus(focused) => {
            if let Some(entry) = s.viewers.terminals.live_nodes.get_mut(key) {
                entry.focused = focused;
            }
        }
    }
}

/// Flush debounced `shell_resize` / `pty_resize` requests. Returns `(changed, next_delay_ms)`.
pub fn poll_resizes(s: &mut State, now: u64) -> (bool, Option<u64>) {
    let mut due: Vec<(String, LiveTarget, u16, u16)> = Vec::new();
    let mut min_rem: Option<u64> = None;

    for (key, entry) in &mut s.viewers.terminals.live_nodes {
        let Some((r, c, deadline)) = entry.pending_resize else {
            continue;
        };
        if now >= deadline {
            entry.pending_resize = None;
            if !entry.ended && entry.last_sent_size != Some((r, c)) {
                entry.last_sent_size = Some((r, c));
                due.push((key.clone(), entry.target.clone(), r, c));
            }
        } else {
            let rem = deadline.saturating_sub(now).max(16);
            min_rem = Some(min_rem.map_or(rem, |cur| cur.min(rem)));
        }
    }

    let changed = !due.is_empty();
    for (_key, target, rows, cols) in due {
        match target {
            LiveTarget::NodeShell { engine, shell } => {
                let remote = store::remote_engine_arg(s, &engine);
                s.rpc.call::<methods::ShellResize>(
                    (shell, rows, cols, remote),
                    |_s, _res, _tx| {},
                );
            }
            LiveTarget::AgentPty {
                session,
                job,
                engine,
            } => {
                s.rpc.call::<methods::PtyResize>(
                    (session, job, rows, cols, engine),
                    |_s, _res, _tx| {},
                );
            }
        }
    }

    (changed, min_rem)
}

/// Restart an exited or disconnected owner node shell via `engine_shell` + fresh `subscribe_shell`.
fn restart_node_shell(s: &mut State, engine: &str, shell: &str, tx: &mut Tx) {
    let key = store::terminal_key(engine, shell);
    let (rows, cols) = s
        .viewers
        .terminals
        .live_nodes
        .get(&key)
        .map(|e| e.term.size())
        .unwrap_or((DEFAULT_ROWS, DEFAULT_COLS));
    detach_by_key(s, &key);
    if let Some(entry) = s.viewers.terminals.live_nodes.get_mut(&key) {
        entry.term.clear_screen();
        entry.ended = false;
        entry.exit = None;
        entry.disconnected_reason = None;
    }

    let remote = store::remote_engine_arg(s, engine);
    let eng_owned = engine.to_owned();
    let shell_owned = shell.to_owned();
    let node_name = store::node_display_name(s, engine);

    s.rpc.call::<methods::EngineShell>(
        (remote, Some(shell_owned.clone()), Some(rows), Some(cols)),
        move |s, res, tx| match res {
            Ok(_) => {
                ensure_node_terminal(s, &eng_owned, &shell_owned, tx);
            }
            Err(err) => {
                let msg = format_terminal_error(Some(err.code), &err.message, &node_name);
                if let Some(entry) = s
                    .viewers
                    .terminals
                    .live_nodes
                    .get_mut(&store::terminal_key(&eng_owned, &shell_owned))
                {
                    entry.disconnected_reason = Some(msg.clone());
                }
                store::notify(s, NoticeKind::Error, msg);
            }
        },
    );
    tx.instant();
}

/// Kill/close the running owner shell (`shell_close`).
fn kill_node_shell(s: &mut State, engine: &str, shell: &str, close_view: bool, host: &ViewHost, tx: &mut Tx) {
    let key = store::terminal_key(engine, shell);
    let remote = store::remote_engine_arg(s, engine);
    detach_by_key(s, &key);

    let eng_owned = engine.to_owned();
    let shell_owned = shell.to_owned();
    let host_clone = host.clone();

    s.rpc
        .call::<methods::ShellClose>((shell_owned.clone(), remote), move |s, res, tx| {
            if let Some(entry) = s.viewers.terminals.live_nodes.get_mut(&key) {
                entry.ended = true;
                entry.exit = Some(JobExit::Killed);
                entry.connected = false;
            }
            if close_view {
                s.viewers.terminals.live_nodes.remove(&key);
                s.viewers
                    .terminals
                    .user_terminals
                    .retain(|t| !(t.shell == shell_owned && t.engine == eng_owned));
                navigate_in_host(s, &host_clone, "/terminals", tx);
            }
            if let Err(err) = res
                && err.code != -32004
            {
                store::notify(s, NoticeKind::Error, err.message);
            }
            store::refresh_live_only(s);
        });
    tx.instant();
}

/// Render `/terminal/:engine/:shell` (`NodeTerminal.tsx`).
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    engine: &str,
    shell: &str,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let dark = dark_theme();
    let popped = is_popout_window(cx);
    let in_tile = matches!(host, ViewHost::Tile { .. });
    let key = store::terminal_key(engine, shell);

    let entry = s.viewers.terminals.live_nodes.get(&key);
    let node_name = store::node_display_name(s, engine);
    let is_remote = store::remote_engine_arg(s, engine).is_some();

    let display_title = entry
        .and_then(|e| e.term.title())
        .filter(|title| !title.trim().is_empty())
        .or_else(|| {
            s.viewers
                .terminals
                .user_terminals
                .iter()
                .find(|u| u.shell == shell && (u.engine == engine || engine == "local"))
                .map(|u| u.name.clone())
        })
        .unwrap_or_else(|| format!("{node_name} · {shell}"));

    let cwd = entry
        .and_then(|e| e.cwd.as_deref())
        .filter(|c| !c.trim().is_empty())
        .or_else(|| {
            s.viewers
                .terminals
                .live_terminals
                .iter()
                .find(|info| info.id == shell)
                .map(|info| info.cwd.as_str())
                .filter(|c| !c.trim().is_empty())
        });

    let ended = entry.is_some_and(|e| e.ended);
    let exit_label = entry.and_then(|e| e.exit.as_ref()).map(exit_text);
    let disconnected_reason = entry.and_then(|e| e.disconnected_reason.as_deref());
    let connected = entry.is_some_and(|e| e.connected);

    // Header shown when full-window (not popped out and not hosted inside a tile frame).
    let header = if !popped && !in_tile {
        let eng_back = host.clone();
        let back_btn = button_with(
            cx,
            vec![icons::arrow_left(14.0, t.fg_secondary)],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                .key(format!("node-term/back/{key}"))
                .has_svg(true),
        )
        .help("All terminals")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            navigate_in_host(s, &eng_back, "/terminals", tx);
        });

        let k_clear = key.clone();
        let clear_btn = button_with(
            cx,
            vec![
                icons::rotate_ccw(12.0, t.fg_secondary),
                text("Clear")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            ],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("node-term/clear/{key}"))
                .has_svg(true),
        )
        .help("Clear scrollback")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(e) = s.viewers.terminals.live_nodes.get(&k_clear) {
                e.term.clear_screen();
            }
            tx.instant();
        });

        let eng_restart = engine.to_owned();
        let shell_restart = shell.to_owned();
        let restart_btn = button_with(
            cx,
            vec![
                icons::refresh_cw(12.0, t.fg_secondary),
                text("Restart")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            ],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("node-term/restart/{key}"))
                .has_svg(true),
        )
        .help("Restart shell")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            restart_node_shell(s, &eng_restart, &shell_restart, tx);
        });

        let eng_kill = engine.to_owned();
        let shell_kill = shell.to_owned();
        let host_kill = host.clone();
        let kill_btn = button_with(
            cx,
            vec![
                icons::power(12.0, t.danger),
                text("Kill")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.danger),
            ],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("node-term/kill/{key}"))
                .disabled(ended)
                .has_svg(true),
        )
        .help("End shell process")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            kill_node_shell(s, &eng_kill, &shell_kill, false, &host_kill, tx);
        });

        let eng_close = engine.to_owned();
        let shell_close = shell.to_owned();
        let host_close = host.clone();
        let close_btn = button_with(
            cx,
            vec![icons::x(14.0, t.fg_tertiary)],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                .key(format!("node-term/close/{key}"))
                .has_svg(true),
        )
        .help("Close terminal")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            kill_node_shell(s, &eng_close, &shell_close, true, &host_close, tx);
        });

        let status_dot_color = if ended {
            t.fg_tertiary
        } else if disconnected_reason.is_some() {
            t.danger
        } else if connected {
            t.success
        } else {
            t.warning
        };

        let mut hdr = row()
            .key(format!("node-term/header/{key}"))
            .w_full()
            .h(52.0)
            .items_center()
            .gap(8.0)
            .px(14.0)
            .fill(t.bg_page)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(back_btn)
            .child(
                el().w(7.0)
                    .h(7.0)
                    .radius(radius::FULL)
                    .fill(status_dot_color),
            )
            .child(icons::terminal(14.0, t.fg_secondary))
            .child(
                text(display_title.clone())
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_primary)
                    .max_lines(1),
            );
        if is_remote {
            hdr = hdr.child(
                row()
                    .items_center()
                    .gap(4.0)
                    .px(7.0)
                    .py(2.0)
                    .radius(radius::FULL)
                    .fill(t.bg_layer_2)
                    .child(icons::server(11.0, t.fg_secondary))
                    .child(
                        text(node_name.clone())
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_secondary),
                    ),
            );
        }
        if let Some(dir) = cwd {
            hdr = hdr.child(
                row()
                    .items_center()
                    .gap(4.0)
                    .px(7.0)
                    .py(2.0)
                    .radius(radius::SM)
                    .fill(t.bg_layer_1)
                    .child(icons::folder(11.0, t.fg_tertiary))
                    .child(
                        text(dir)
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_tertiary)
                            .max_lines(1),
                    ),
            );
        }
        Some(
            hdr.child(spacer())
                .child(clear_btn)
                .child(restart_btn)
                .child(kill_btn)
                .child(close_btn),
        )
    } else {
        None
    };

    // Disconnected alert banner.
    let disconnected_banner = disconnected_reason.map(|reason| {
        let eng_re = engine.to_owned();
        let shell_re = shell.to_owned();
        let recon_btn = button_with(
            cx,
            vec![
                icons::refresh_cw(12.0, t.fg_primary),
                text("Reconnect")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_primary),
            ],
            ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Xs)
                .key(format!("node-term/reconnect/{key}"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            ensure_node_terminal(s, &eng_re, &shell_re, tx);
        });

        row()
            .key(format!("node-term/disconnected/{key}"))
            .w_full()
            .items_center()
            .gap(8.0)
            .px(14.0)
            .py(8.0)
            .fill(t.danger_bg)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.danger_border.alpha(0.45))
            .child(icons::wifi_off(14.0, t.danger))
            .child(
                text(reason)
                    .font(text_xs(weight::MEDIUM))
                    .color(t.danger)
                    .max_lines(2),
            )
            .child(spacer())
            .child(recon_btn)
    });

    // Exited status banner.
    let exited_banner = if ended {
        let eng_rs = engine.to_owned();
        let shell_rs = shell.to_owned();
        let host_cl = host.clone();
        let eng_cl = engine.to_owned();
        let shell_cl = shell.to_owned();
        let msg = match exit_label {
            Some(ref label) => format!("Shell exited ({label})."),
            None => "Shell exited.".to_owned(),
        };
        Some(
            row()
                .key(format!("node-term/exited/{key}"))
                .w_full()
                .items_center()
                .gap(8.0)
                .px(14.0)
                .py(8.0)
                .fill(t.bg_layer_1)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(icons::terminal(13.0, t.fg_tertiary))
                .child(
                    text(msg)
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(spacer())
                .child(
                    button_with(
                        cx,
                        vec![
                            icons::refresh_cw(12.0, t.fg_primary),
                            text("Restart")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_primary),
                        ],
                        ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Xs)
                            .key(format!("node-term/exit-restart/{key}"))
                            .has_svg(true),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        restart_node_shell(s, &eng_rs, &shell_rs, tx);
                    }),
                )
                .child(
                    button_with(
                        cx,
                        vec![text("Close")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary)],
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("node-term/exit-close/{key}")),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        kill_node_shell(s, &eng_cl, &shell_cl, true, &host_cl, tx);
                    }),
                ),
        )
    } else {
        None
    };

    // Terminal grid surface on fixed dark canvas (`crate::theme::dark().background`).
    let term_surface = match entry {
        Some(live) => {
            let opts = TermViewOpts {
                key: format!("node-term-grid/{key}"),
                focused: live.focused,
                min_rows: 12,
                max_rows: None,
                fill: true,
                font_size: 13.0,
            };
            let key_in = key.clone();
            live.term.with_term(|term| {
                term_view(term, &opts, cx, move |s, input, tx| {
                    handle_term_input(s, &key_in, input, tx);
                })
            })
        }
        None => {
            let eng_con = engine.to_owned();
            let shell_con = shell.to_owned();
            col()
                .key(format!("node-term/connecting/{key}"))
                .w_full()
                .h_full()
                .center()
                .gap(10.0)
                .child(icons::loader_2(18.0, dark.fg_secondary))
                .child(
                    text(format!("Connecting to {node_name}…"))
                        .font(text_xs(weight::MEDIUM))
                        .color(dark.fg_secondary),
                )
                .child(
                    button_with(
                        cx,
                        vec![text("Connect")
                            .font(text_xs(weight::MEDIUM))
                            .color(dark.fg_primary)],
                        ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Xs)
                            .key(format!("node-term/connect-btn/{key}")),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        ensure_node_terminal(s, &eng_con, &shell_con, tx);
                    }),
                )
        }
    };

    let composer_dock = terminal_composer::view_for_node(s, cx, engine, shell, &display_title, host);

    col()
        .key(format!("node-term/root/{key}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(dark.background)
        .children(header)
        .children(disconnected_banner)
        .children(exited_banner)
        .child(
            el().key(format!("node-term/stage/{key}"))
                .w_full()
                .min_w(0.0)
                .grow(1.0)
                .min_h(0.0)
                .fill(dark.background)
                .child(term_surface),
        )
        .child(composer_dock)
}

/// Render a live PTY tile (`TileKind::Terminals`), supporting both `session/job` agent PTYs and
/// `engine:shell` owner terminals with `crate::term` + bottom command composer.
pub fn view_pty(s: &State, cx: &mut Cx<State>, pty_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let dark = dark_theme();
    let target = parse_pty_target(s, pty_id);
    let key = match &target {
        LiveTarget::NodeShell { engine, shell } => store::terminal_key(engine, shell),
        LiveTarget::AgentPty { session, job, .. } => format!("pty:{session}/{job}"),
    };
    let entry = s.viewers.terminals.live_nodes.get(&key);

    let title = entry
        .and_then(|e| e.term.title())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| match &target {
            LiveTarget::NodeShell { engine, shell } => {
                format!("{} · {shell}", store::node_display_name(s, engine))
            }
            LiveTarget::AgentPty { job, .. } => format!("Terminal {job}"),
        });

    let ended = entry.is_some_and(|e| e.ended);
    let exit_label = entry.and_then(|e| e.exit.as_ref()).map(exit_text);
    let disconnected = entry.and_then(|e| e.disconnected_reason.as_deref());

    let pty_reconnect = pty_id.to_owned();
    let k_clear = key.clone();
    let target_stop = target.clone();
    let host_stop = host.clone();

    let status_color = if ended {
        t.fg_tertiary
    } else if disconnected.is_some() {
        t.danger
    } else if entry.is_some_and(|e| e.connected) {
        t.success
    } else {
        t.warning
    };

    let mut toolbar = row()
        .key(format!("pty-tile/toolbar/{key}"))
        .w_full()
        .h(36.0)
        .items_center()
        .gap(8.0)
        .px(10.0)
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            el().w(7.0)
                .h(7.0)
                .radius(radius::FULL)
                .fill(status_color),
        )
        .child(icons::terminal(13.0, t.fg_secondary))
        .child(
            text(title)
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .max_lines(1),
        )
        .children(exit_label.map(|lbl| {
            text(lbl)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary)
        }))
        .child(spacer())
        .child(
            button_with(
                cx,
                vec![icons::rotate_ccw(12.0, t.fg_secondary)],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("pty-tile/clear/{key}"))
                    .has_svg(true),
            )
            .help("Clear screen")
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if let Some(e) = s.viewers.terminals.live_nodes.get(&k_clear) {
                    e.term.clear_screen();
                }
                tx.instant();
            }),
        )
        .child(
            button_with(
                cx,
                vec![icons::refresh_cw(12.0, t.fg_secondary)],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("pty-tile/reconnect/{key}"))
                    .has_svg(true),
            )
            .help("Reconnect PTY")
            .on_press(move |s: &mut State, tx: &mut Tx| {
                ensure_pty_tile(s, &pty_reconnect, tx);
            }),
        );
    if !ended {
        toolbar = toolbar.child(
            button_with(
                cx,
                vec![icons::square(11.0, t.danger)],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("pty-tile/stop/{key}"))
                    .has_svg(true),
            )
            .help("Stop running terminal")
            .on_press(move |s: &mut State, tx: &mut Tx| match &target_stop {
                LiveTarget::NodeShell { engine, shell } => {
                    kill_node_shell(s, engine, shell, false, &host_stop, tx);
                }
                LiveTarget::AgentPty {
                    session,
                    job,
                    engine,
                } => {
                    if let Some(eng) = engine.clone() {
                        s.rpc.call::<methods::TerminalCancel>(
                            (session.clone(), job.clone(), Some(eng)),
                            |_s, _res, _tx| {},
                        );
                    } else {
                        s.rpc.call::<methods::CancelJob>(
                            (session.clone(), job.clone()),
                            |_s, _res, _tx| {},
                        );
                    }
                    tx.instant();
                }
            }),
        );
    }

    let body = match entry {
        Some(live) => {
            let opts = TermViewOpts {
                key: format!("pty-tile-grid/{key}"),
                focused: live.focused,
                min_rows: 10,
                max_rows: None,
                fill: true,
                font_size: 12.5,
            };
            let key_in = key.clone();
            live.term.with_term(|term| {
                term_view(term, &opts, cx, move |s, input, tx| {
                    handle_term_input(s, &key_in, input, tx);
                })
            })
        }
        None => {
            let pty_attach = pty_id.to_owned();
            col()
                .key(format!("pty-tile/connect/{key}"))
                .w_full()
                .h_full()
                .center()
                .gap(8.0)
                .child(icons::terminal(18.0, dark.fg_secondary))
                .child(
                    text("Live terminal not attached")
                        .font(text_xs(weight::MEDIUM))
                        .color(dark.fg_secondary),
                )
                .child(
                    button_with(
                        cx,
                        vec![text("Attach")
                            .font(text_xs(weight::MEDIUM))
                            .color(dark.fg_primary)],
                        ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Xs)
                            .key(format!("pty-tile/attach-btn/{key}")),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        ensure_pty_tile(s, &pty_attach, tx);
                    }),
                )
        }
    };

    col()
        .key(format!("pty-tile/root/{key}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(dark.background)
        .child(toolbar)
        .children(disconnected.map(|reason| {
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .px(10.0)
                .py(6.0)
                .fill(t.danger_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.danger_border.alpha(0.45))
                .child(icons::wifi_off(12.0, t.danger))
                .child(
                    text(reason)
                        .font(text_xs(weight::NORMAL))
                        .color(t.danger)
                        .max_lines(2),
                )
        }))
        .child(
            el().key(format!("pty-tile/stage/{key}"))
                .w_full()
                .min_w(0.0)
                .grow(1.0)
                .min_h(0.0)
                .fill(dark.background)
                .child(body),
        )
        .child(terminal_composer::view(s, cx, pty_id))
}
