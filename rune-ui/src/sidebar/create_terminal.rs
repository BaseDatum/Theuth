//! Inline terminal launcher sub-view inside `LibraryPopover` for spawning a shell terminal
//! with working directory / project / shell / local or cloud mesh node selection.
//!
//! Ports `components/sidebar/CreateTerminal.tsx` + Surface 4 Library parity (`CONTRACT.md` §L.8).
//! Owned by the `sidebar-library-parity` lane.

#![allow(dead_code)]

use std::sync::atomic::{AtomicU64, Ordering};

use rune::{
    Color, Cursor, Cx, El, Key, KeyEvent, LoopSpec, Mods, ScrollSpec, TextEdit, Tx, col, el, row,
    text, text_input,
};

use crate::app::State;
use crate::composer_meta::money::{ago, now_ms};
use crate::icons;
use crate::new_chat::pickers::age;
use crate::sidebar::library_popover::{
    DropPlacement, LibraryItemKind, LibrarySubView, OpenMode, UserTerminalItem,
    attach_deferred_create_drag, attach_payload_drag, default_project_for_new, open_library_target,
    terminal_target,
};
use crate::theme::{self, radius, tok, weight};
use crate::wire::methods;
use crate::wire::types::{MeshStatus, PeerPath};

static SHELL_SEQ: AtomicU64 = AtomicU64::new(1);

const DEFAULT_SHELL_CHOICES: &[&str] = &["zsh", "bash", "fish"];

/// A selectable engine node in the terminal launcher (`CreateTerminal.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalNode {
    /// Engine id (`""` if mesh status has not loaded yet for the local engine).
    pub id: String,
    /// Stable UI key (`"local"` for this machine, otherwise `peer.id`).
    pub key_id: String,
    /// Display name (`mesh.self_name` / `"This machine"` or `peer.name`).
    pub name: String,
    pub is_local: bool,
    pub reachable: bool,
    pub path: PeerPath,
    pub last_seen_ms: u64,
    pub status: String,
}

/// Switch `LibraryPopover` into the `CreateTerminal` launcher, seeding active project and fetching
/// available shells once if not yet loaded.
pub(crate) fn open_terminal_launcher(s: &mut State) {
    s.sidebar.library.subview = LibrarySubView::CreateTerminal;
    s.sidebar.library.error = None;
    s.sidebar.library.set_open_row_menu(None);
    if s.sidebar.library.terminal_project().is_none() {
        let default_proj = default_project_for_new(s);
        if let Some(ref proj_name) = default_proj
            && s.sidebar.library.terminal_cwd().text.trim().is_empty()
            && let Some(dir) = project_cwd(s, proj_name)
        {
            s.sidebar.library.terminal_cwd_mut().replace_text(&dir);
        }
        s.sidebar.library.set_terminal_project(default_proj);
    }
    if !s.sidebar.library.shells_loaded() {
        s.rpc.call::<methods::ShellsList>((None,), |s, res, _tx| {
            if let Ok(shells) = res {
                s.sidebar.library.set_available_shells(shells);
            }
        });
    }
}

fn project_cwd(s: &State, project_name: &str) -> Option<String> {
    s.pickers
        .projects
        .iter()
        .find(|p| p.name == project_name)
        .and_then(|p| {
            p.metadata
                .get("cwd")
                .or_else(|| p.metadata.get("root"))
                .or_else(|| p.metadata.get("path"))
                .cloned()
        })
        .filter(|d| !d.trim().is_empty())
}

/// Build the ordered list of terminal target nodes (`CreateTerminal.tsx` `useNodes`):
/// local machine first, then reachable peers alphabetically, then offline peers alphabetically.
pub fn terminal_nodes(mesh: Option<&MeshStatus>, now: u64) -> Vec<TerminalNode> {
    let mut out = Vec::new();
    match mesh {
        Some(m) => {
            let local_name = if m.self_name.trim().is_empty() {
                "This machine".to_owned()
            } else {
                m.self_name.clone()
            };
            out.push(TerminalNode {
                id: m.self_id.clone(),
                key_id: "local".to_owned(),
                name: local_name,
                is_local: true,
                reachable: true,
                path: PeerPath::Lan,
                last_seen_ms: 0,
                status: "this machine".to_owned(),
            });

            let mut peers: Vec<_> = m.peers.iter().collect();
            peers.sort_by(|a, b| {
                b.reachable
                    .cmp(&a.reachable)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                    .then_with(|| a.id.cmp(&b.id))
            });

            for p in peers {
                let status = if p.reachable {
                    match p.path {
                        PeerPath::Relay => "via relay".to_owned(),
                        PeerPath::Lan => "LAN".to_owned(),
                        PeerPath::Offline => String::new(),
                    }
                } else if p.last_seen_ms > 0 {
                    format!("offline · {}", age(p.last_seen_ms, now))
                } else {
                    "offline".to_owned()
                };
                let display_name = if p.name.trim().is_empty() {
                    p.id.chars().take(8).collect()
                } else {
                    p.name.clone()
                };
                out.push(TerminalNode {
                    id: p.id.clone(),
                    key_id: p.id.clone(),
                    name: display_name,
                    is_local: false,
                    reachable: p.reachable,
                    path: p.path,
                    last_seen_ms: p.last_seen_ms,
                    status,
                });
            }
        }
        None => {
            out.push(TerminalNode {
                id: String::new(),
                key_id: "local".to_owned(),
                name: "This machine".to_owned(),
                is_local: true,
                reachable: true,
                path: PeerPath::Lan,
                last_seen_ms: 0,
                status: "this machine".to_owned(),
            });
        }
    }
    out
}

/// Generate a fresh unique shell id for `methods::EngineShell` (`sh-<ts>-<seq>`).
pub fn fresh_shell_id() -> String {
    let seq = SHELL_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = now_ms();
    format!("sh-{ts:x}-{seq}")
}

/// Compute a readable, non-colliding display name for a newly spawned terminal.
pub fn terminal_name(node_name: &str, is_local: bool, existing: &[UserTerminalItem]) -> String {
    let base = if is_local || node_name.trim().is_empty() {
        "Terminal".to_owned()
    } else {
        format!("Terminal · {}", node_name.trim())
    };
    if !existing.iter().any(|item| item.name == base) {
        return base;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base} #{n}");
        if !existing.iter().any(|item| item.name == candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Map raw RPC error text into user-facing terminal spawn copy (`CreateTerminal.tsx`).
pub fn format_terminal_error(raw: &str) -> String {
    let lower = raw.to_lowercase();
    if lower.is_empty() {
        "Failed to open terminal.".to_owned()
    } else if lower.contains("unreachable") || lower.contains("offline") {
        "Node is offline or unreachable.".to_owned()
    } else if lower.contains("timeout") || lower.contains("timed out") {
        "Timed out connecting to node.".to_owned()
    } else if lower.contains("disabled") && lower.contains("shell") {
        "Terminal is disabled on this node.".to_owned()
    } else {
        raw.to_owned()
    }
}

/// Map JSON-RPC error code + message into user-facing copy, matching `CreateTerminal.tsx`'s
/// `-32015` / `-32601` older-peer check.
pub fn format_terminal_error_with_code(code: i64, raw: &str, machine: &str) -> String {
    let lower = raw.to_lowercase();
    if code == -32015
        || code == -32601
        || lower.contains("method not found")
        || lower.contains("unknown method")
    {
        let label = if machine.trim().is_empty() {
            "This machine"
        } else {
            machine.trim()
        };
        return format!(
            "{label} is running an older engine that does not support opening a terminal."
        );
    }
    format_terminal_error(raw)
}

/// Spawn a new shell on the chosen engine (`None` = local) via `methods::EngineShell`, record it
/// in `s.sidebar.library.user_terminals`, and open `TileKind::Terminals`.
pub fn create_user_terminal(
    s: &mut State,
    node_id: Option<String>,
    node_key: String,
    node_name: String,
    is_local: bool,
    mode: OpenMode,
    tx: &mut Tx,
) {
    create_user_terminal_with_placement(s, node_id, node_key, node_name, is_local, mode, None, tx);
}

/// Spawn a new shell with explicit [`OpenMode`] or drag [`DropPlacement`].
#[allow(clippy::too_many_arguments)]
pub fn create_user_terminal_with_placement(
    s: &mut State,
    node_id: Option<String>,
    node_key: String,
    node_name: String,
    is_local: bool,
    mode: OpenMode,
    placement: Option<DropPlacement>,
    _tx: &mut Tx,
) {
    if s.sidebar.library.creating {
        return;
    }
    let shell_id = fresh_shell_id();
    let engine_param = if is_local {
        None
    } else {
        node_id.filter(|id| !id.is_empty())
    };
    let display_name = terminal_name(&node_name, is_local, &s.sidebar.library.user_terminals);
    let cwd = {
        let raw = s.sidebar.library.terminal_cwd().text.trim();
        if raw.is_empty() {
            None
        } else {
            Some(raw.to_owned())
        }
    };
    let project = s.sidebar.library.terminal_project().map(str::to_owned);
    let shell_program = s.sidebar.library.terminal_shell().map(str::to_owned);
    let machine_label = node_name.clone();

    s.sidebar.library.creating = true;
    s.sidebar.library.error = None;
    s.sidebar
        .library
        .set_pending_new(Some(LibraryItemKind::Terminal));
    s.sidebar.library.set_pending_terminal_node(Some(node_key));

    s.rpc.call::<methods::EngineShell>(
        (engine_param, Some(shell_id), None, None),
        move |s, res, tx| {
            s.sidebar.library.creating = false;
            s.sidebar.library.set_pending_new(None);
            s.sidebar.library.set_pending_terminal_node(None);
            match res {
                Ok(shell) => {
                    s.sidebar.library.error = None;
                    let item = UserTerminalItem {
                        shell: shell.shell.clone(),
                        engine: shell.engine.clone(),
                        name: display_name.clone(),
                        created_ms: now_ms(),
                    };
                    s.sidebar.library.user_terminals.push(item);
                    let target = terminal_target(
                        &shell.engine,
                        &shell.shell,
                        &display_name,
                        cwd.as_deref(),
                        project.as_deref(),
                        shell_program.as_deref(),
                    );
                    open_library_target(s, target, mode, placement.clone(), tx);
                }
                Err(err) => {
                    s.sidebar.library.error = Some(format_terminal_error_with_code(
                        err.code,
                        &err.message,
                        &machine_label,
                    ));
                }
            }
        },
    );
}

/// Compact pill selector chip used for Project and Shell options inside `CreateTerminal`.
fn selector_pill(
    cx: &Cx<State>,
    key: String,
    label: String,
    selected: bool,
    disabled: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    el().key(key)
        .role("button")
        .label(label.clone())
        .px(7.0)
        .py(3.0)
        .radius(radius::FULL)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .disabled(disabled)
        .focusable(!disabled)
        .press_on_return()
        .fill(if selected {
            t.sidebar_accent
        } else {
            t.muted.alpha(0.5)
        })
        .border(
            1.0,
            if selected {
                t.sidebar_ring.alpha(0.5)
            } else {
                t.border_subtle
            },
        )
        .hover_fill(t.sidebar_accent.alpha(0.8))
        .child(
            text(label)
                .font(theme::text_px(
                    11.0,
                    14.0,
                    if selected {
                        weight::MEDIUM
                    } else {
                        weight::NORMAL
                    },
                ))
                .color(if selected {
                    t.sidebar_accent_foreground
                } else {
                    t.fg_secondary
                })
                .truncate(),
        )
        .on_press(on_press)
}

/// Render the `CreateTerminal` inline launcher sub-view inside `LibraryPopover`:
/// working directory, project selector, shell selector, and local/cloud node picker.
pub fn create_terminal_view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let now = now_ms();
    let nodes = terminal_nodes(s.pickers.mesh.as_ref(), now);
    let creating = s.sidebar.library.creating;
    let pending_node = s.sidebar.library.pending_terminal_node();
    let can_popout = crate::panes::lib_popout::can_popout() || s.new_chat.can_popout;
    let dragging = s.panes.sidebar_drag.is_some();

    let back_header = row()
        .key("sidebar/lib/term/header")
        .w_full()
        .items_center()
        .gap(6.0)
        .px(4.0)
        .py(3.0)
        .child(
            row()
                .key("sidebar/lib/term/back")
                .role("button")
                .label("Back to Library")
                .items_center()
                .gap(6.0)
                .h(26.0)
                .px(6.0)
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .hover_fill(t.sidebar_accent.alpha(0.6))
                .child(icons::arrow_left(14.0, t.fg_secondary))
                .child(
                    text("New terminal")
                        .font(theme::text_px(13.0, 18.0, weight::MEDIUM))
                        .color(t.fg_primary),
                )
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.sidebar.library.subview = LibrarySubView::Main;
                    s.sidebar.library.error = None;
                }),
        );

    // Inline working directory input.
    let cwd_row = col()
        .key("sidebar/lib/term/cwd-section")
        .w_full()
        .gap(3.0)
        .px(6.0)
        .pt(4.0)
        .child(
            text("Working directory")
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary),
        )
        .child(
            row()
                .key("sidebar/lib/term/cwd-box")
                .w_full()
                .h(28.0)
                .items_center()
                .gap(6.0)
                .px(7.0)
                .radius(radius::SM)
                .fill(t.muted.alpha(0.45))
                .border(1.0, t.border_subtle)
                .child(icons::folder(12.0, t.fg_tertiary))
                .child(
                    text_input(
                        s.sidebar.library.terminal_cwd(),
                        theme::text_px(12.0, 16.0, weight::NORMAL),
                    )
                    .key("sidebar/lib/term/cwd-input")
                    .single_line()
                    .label("Working directory")
                    .placeholder("Default (~ or project root)", t.fg_tertiary)
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0)
                    .on_edit(|s: &mut State| -> &mut TextEdit {
                        s.sidebar.library.terminal_cwd_mut()
                    }),
                ),
        );

    // Project selector pills (active non-archived projects).
    let active_projects: Vec<String> = s
        .pickers
        .projects
        .iter()
        .filter(|p| p.status != "archived")
        .map(|p| p.name.clone())
        .collect();
    let selected_project = s.sidebar.library.terminal_project();

    let project_section = if !active_projects.is_empty() {
        let mut pills = row()
            .key("sidebar/lib/term/project-pills")
            .w_full()
            .flex_wrap()
            .gap(4.0)
            .child(selector_pill(
                cx,
                "sidebar/lib/term/proj/none".to_owned(),
                "None".to_owned(),
                selected_project.is_none(),
                creating,
                |s: &mut State, _tx: &mut Tx| {
                    s.sidebar.library.set_terminal_project(None);
                },
            ));
        for (idx, proj) in active_projects.iter().take(6).enumerate() {
            let is_sel = selected_project == Some(proj.as_str());
            let proj_clone = proj.clone();
            pills = pills.child(selector_pill(
                cx,
                format!("sidebar/lib/term/proj/{idx}/{proj}"),
                proj.clone(),
                is_sel,
                creating,
                move |s: &mut State, _tx: &mut Tx| {
                    s.sidebar.library.set_terminal_project(Some(proj_clone.clone()));
                    if let Some(dir) = project_cwd(s, &proj_clone) {
                        s.sidebar.library.terminal_cwd_mut().replace_text(&dir);
                    }
                },
            ));
        }
        Some(
            col()
                .key("sidebar/lib/term/project-section")
                .w_full()
                .gap(4.0)
                .px(6.0)
                .pt(4.0)
                .child(
                    text("Project")
                        .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                )
                .child(pills),
        )
    } else {
        None
    };

    // Shell selector pills (`Default` + `zsh` / `bash` / `fish` or `ShellsList` entries).
    let selected_shell = s.sidebar.library.terminal_shell();
    let shell_choices: Vec<String> = {
        let mut seen = Vec::new();
        for sh in s.sidebar.library.available_shells() {
            let trimmed = sh.trim();
            if !trimmed.is_empty() && !seen.iter().any(|x| x == trimmed) {
                seen.push(trimmed.to_owned());
            }
        }
        if seen.is_empty() {
            for &sh in DEFAULT_SHELL_CHOICES {
                seen.push(sh.to_owned());
            }
        }
        seen
    };
    let mut shell_pills = row()
        .key("sidebar/lib/term/shell-pills")
        .w_full()
        .flex_wrap()
        .gap(4.0)
        .child(selector_pill(
            cx,
            "sidebar/lib/term/shell/default".to_owned(),
            "Default".to_owned(),
            selected_shell.is_none(),
            creating,
            |s: &mut State, _tx: &mut Tx| {
                s.sidebar.library.set_terminal_shell(None);
            },
        ));
    for (idx, sh) in shell_choices.iter().take(5).enumerate() {
        let is_sel = selected_shell == Some(sh.as_str());
        let sh_clone = sh.clone();
        shell_pills = shell_pills.child(selector_pill(
            cx,
            format!("sidebar/lib/term/shell/{idx}/{sh}"),
            sh.clone(),
            is_sel,
            creating,
            move |s: &mut State, _tx: &mut Tx| {
                s.sidebar.library.set_terminal_shell(Some(sh_clone.clone()));
            },
        ));
    }

    let shell_section = col()
        .key("sidebar/lib/term/shell-section")
        .w_full()
        .gap(4.0)
        .px(6.0)
        .pt(4.0)
        .child(
            text("Shell")
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary),
        )
        .child(shell_pills);

    let section_label = text("Choose a machine")
        .key("sidebar/lib/term/section-label")
        .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
        .color(t.fg_tertiary)
        .px(8.0)
        .pt(6.0)
        .pb(2.0);

    let mut list_col = col()
        .key("sidebar/lib/term/list")
        .role("list")
        .w_full()
        .max_h(220.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .gap(2.0);

    for (idx, node) in nodes.into_iter().enumerate() {
        let is_pending = pending_node == Some(node.key_id.as_str());
        let is_disabled = !node.reachable || creating;

        let dot_el = if is_pending {
            icons::loader_2(13.0, t.fg_tertiary)
                .looping(LoopSpec::rotation(1.0).essential(true))
        } else if node.reachable {
            el().key(format!("sidebar/lib/term/node/{idx}/dot-slot"))
                .size(14.0, 14.0)
                .center()
                .child(
                    el().key(format!("sidebar/lib/term/node/{idx}/dot"))
                        .size(6.0, 6.0)
                        .radius(radius::FULL)
                        .fill(t.status_success_fg),
                )
        } else {
            el().key(format!("sidebar/lib/term/node/{idx}/dot-slot"))
                .size(14.0, 14.0)
                .center()
                .child(
                    el().key(format!("sidebar/lib/term/node/{idx}/dot"))
                        .size(6.0, 6.0)
                        .radius(radius::FULL)
                        .border(1.5, t.fg_tertiary.alpha(0.6)),
                )
        };

        let status_el = if !node.is_local && node.reachable && node.path == PeerPath::Relay {
            el().key(format!("sidebar/lib/term/node/{idx}/relay"))
                .px(6.0)
                .py(1.0)
                .radius(radius::FULL)
                .fill(t.accent)
                .group_opacity(1.0, 0.0)
                .child(
                    text("via relay")
                        .font(theme::text_px(10.5, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                )
        } else if !node.status.is_empty() {
            text(node.status.clone())
                .key(format!("sidebar/lib/term/node/{idx}/status"))
                .font(theme::text_px(11.0, 14.0, weight::NORMAL).features("'tnum' 1"))
                .color(t.fg_tertiary)
                .group_opacity(1.0, 0.0)
        } else {
            el().key(format!("sidebar/lib/term/node/{idx}/status-empty"))
        };

        let id_tab = node.id.clone();
        let key_tab = node.key_id.clone();
        let name_tab = node.name.clone();
        let local_tab = node.is_local;

        let id_cmd = node.id.clone();
        let key_cmd = node.key_id.clone();
        let name_cmd = node.name.clone();
        let local_cmd = node.is_local;

        let id_ctrl = node.id.clone();
        let key_ctrl = node.key_id.clone();
        let name_ctrl = node.name.clone();
        let local_ctrl = node.is_local;

        let id_alt = node.id.clone();
        let key_alt = node.key_id.clone();
        let name_alt = node.name.clone();
        let local_alt = node.is_local;

        let id_shift = node.id.clone();
        let key_shift = node.key_id.clone();
        let name_shift = node.name.clone();
        let local_shift = node.is_local;

        let id_mid = node.id.clone();
        let key_mid = node.key_id.clone();
        let name_mid = node.name.clone();
        let local_mid = node.is_local;

        let id_drag = node.id.clone();
        let key_drag = node.key_id.clone();
        let name_drag = node.name.clone();
        let local_drag = node.is_local;

        let mut main_btn = row()
            .key(format!("sidebar/lib/term/node/{idx}/main"))
            .role("button")
            .label(format!("New terminal on {}", node.name))
            .grow(1.0)
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .cursor(if is_disabled {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .disabled(is_disabled)
            .focusable(!is_disabled)
            .press_on_return()
            .child(dot_el)
            .child(
                text(node.name.clone())
                    .key(format!("sidebar/lib/term/node/{idx}/name"))
                    .font(theme::text_px(12.5, 18.0, weight::NORMAL))
                    .color(if node.reachable {
                        t.fg_primary
                    } else {
                        t.fg_tertiary
                    })
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0)
                    .help_when_truncated(node.name.clone()),
            );

        if !is_disabled {
            main_btn = main_btn
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    create_user_terminal(
                        s,
                        Some(id_tab.clone()),
                        key_tab.clone(),
                        name_tab.clone(),
                        local_tab,
                        OpenMode::Tab,
                        tx,
                    );
                })
                .on_press_with(Mods::CMD, move |s: &mut State, tx: &mut Tx| {
                    create_user_terminal(
                        s,
                        Some(id_cmd.clone()),
                        key_cmd.clone(),
                        name_cmd.clone(),
                        local_cmd,
                        OpenMode::Pane,
                        tx,
                    );
                })
                .on_press_with(Mods::CTRL, move |s: &mut State, tx: &mut Tx| {
                    create_user_terminal(
                        s,
                        Some(id_ctrl.clone()),
                        key_ctrl.clone(),
                        name_ctrl.clone(),
                        local_ctrl,
                        OpenMode::Pane,
                        tx,
                    );
                })
                .on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
                    create_user_terminal(
                        s,
                        Some(id_alt.clone()),
                        key_alt.clone(),
                        name_alt.clone(),
                        local_alt,
                        OpenMode::Pane,
                        tx,
                    );
                })
                .on_press_with(Mods::SHIFT, move |s: &mut State, tx: &mut Tx| {
                    create_user_terminal(
                        s,
                        Some(id_shift.clone()),
                        key_shift.clone(),
                        name_shift.clone(),
                        local_shift,
                        OpenMode::Window,
                        tx,
                    );
                })
                .on_middle_press(move |s: &mut State, tx: &mut Tx| {
                    create_user_terminal(
                        s,
                        Some(id_mid.clone()),
                        key_mid.clone(),
                        name_mid.clone(),
                        local_mid,
                        OpenMode::Pane,
                        tx,
                    );
                });
            let drag_label = format!("New terminal ({})", node.name);
            main_btn = attach_deferred_create_drag(main_btn, drag_label, move |s, placement, tx| {
                create_user_terminal_with_placement(
                    s,
                    Some(id_drag.clone()),
                    key_drag.clone(),
                    name_drag.clone(),
                    local_drag,
                    OpenMode::Tab,
                    Some(placement),
                    tx,
                );
            });
        }

        let mut node_row = row()
            .key(format!("sidebar/lib/term/node/{idx}/{}", node.key_id))
            .hover_group()
            .w_full()
            .min_h(32.0)
            .items_center()
            .gap(4.0)
            .px(8.0)
            .py(5.0)
            .radius(radius::SM)
            .dim(if !node.reachable {
                0.55
            } else if creating && !is_pending {
                0.6
            } else {
                1.0
            })
            .child(main_btn)
            .child(status_el);

        if !is_disabled {
            let id_split = node.id.clone();
            let key_split = node.key_id.clone();
            let name_split = node.name.clone();
            let local_split = node.is_local;

            let id_win = node.id.clone();
            let key_win = node.key_id.clone();
            let name_win = node.name.clone();
            let local_win = node.is_local;

            let mut hover_btns = row()
                .key(format!("sidebar/lib/term/node/{idx}/hover-btns"))
                .items_center()
                .gap(2.0)
                .group_opacity(0.0, 1.0)
                .child(
                    el().key(format!("sidebar/lib/term/node/{idx}/split"))
                        .role("button")
                        .label(format!("Open terminal on {} in split pane", node.name))
                        .help("Open in split pane (⌘ click)")
                        .size(20.0, 20.0)
                        .center()
                        .radius(5.0)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .hover_fill(t.sidebar_accent)
                        .child(icons::columns_2(12.0, t.fg_secondary))
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            create_user_terminal(
                                s,
                                Some(id_split.clone()),
                                key_split.clone(),
                                name_split.clone(),
                                local_split,
                                OpenMode::Pane,
                                tx,
                            );
                        }),
                );

            if can_popout {
                hover_btns = hover_btns.child(
                    el().key(format!("sidebar/lib/term/node/{idx}/win"))
                        .role("button")
                        .label(format!("Open terminal on {} in new window", node.name))
                        .help("Open in new window (⇧ click)")
                        .size(20.0, 20.0)
                        .center()
                        .radius(5.0)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .hover_fill(t.sidebar_accent)
                        .child(icons::app_window(12.0, t.fg_secondary))
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            create_user_terminal(
                                s,
                                Some(id_win.clone()),
                                key_win.clone(),
                                name_win.clone(),
                                local_win,
                                OpenMode::Window,
                                tx,
                            );
                        }),
                );
            }

            node_row = node_row
                .hover_fill(t.sidebar_accent.alpha(0.6))
                .child(hover_btns);
        }

        list_col = list_col.child(node_row);
    }

    let mut root = col()
        .key("sidebar/lib/term/root")
        .w_full()
        .gap(2.0)
        .dim(if dragging { 0.0 } else { 1.0 })
        .on_key_preview(|s: &mut State, ev: &KeyEvent, _tx: &mut Tx| -> bool {
            if (ev.key == Key::Left && ev.mods.is_empty()) || ev.key == Key::Escape {
                s.sidebar.library.subview = LibrarySubView::Main;
                s.sidebar.library.error = None;
                return true;
            }
            false
        })
        .child(back_header)
        .child(
            el().key("sidebar/lib/term/sep")
                .w_full()
                .h(1.0)
                .fill(t.border_subtle),
        )
        .child(cwd_row);

    if let Some(proj_sec) = project_section {
        root = root.child(proj_sec);
    }

    root = root
        .child(shell_section)
        .child(
            el().key("sidebar/lib/term/sep-nodes")
                .w_full()
                .h(1.0)
                .mt(4.0)
                .fill(t.border_subtle),
        )
        .child(section_label)
        .child(list_col);

    if let Some(err) = s.sidebar.library.error.as_ref() {
        root = root.child(
            el().key("sidebar/lib/term/error")
                .role("alert")
                .w_full()
                .mt(4.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border.alpha(0.4))
                .child(
                    text(err.clone())
                        .font(theme::text_xs_mono(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .wrap(),
                ),
        );
    }

    root
}

/// Standalone `CreateTerminalMenu` combining the node launcher with any user-created terminals
/// recorded in `s.sidebar.library.user_terminals` (`CreateTerminal.tsx` `CreateTerminalMenu`).
pub fn create_terminal_menu(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let now = now_ms();
    let can_popout = crate::panes::lib_popout::can_popout() || s.new_chat.can_popout;
    let mut root = col()
        .key("sidebar/lib/term/menu")
        .w_full()
        .gap(4.0)
        .child(create_terminal_view(s, cx));

    if !s.sidebar.library.user_terminals.is_empty() {
        let mut recent = col()
            .key("sidebar/lib/term/recent-list")
            .w_full()
            .gap(2.0)
            .child(
                text("Open terminals")
                    .key("sidebar/lib/term/recent-heading")
                    .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_tertiary)
                    .px(8.0)
                    .pt(4.0)
                    .pb(2.0),
            );

        for (idx, item) in s.sidebar.library.user_terminals.iter().rev().enumerate() {
            let target = terminal_target(&item.engine, &item.shell, &item.name, None, None, None);
            let rel = ago(item.created_ms, now);

            let t_tab = target.clone();
            let t_cmd = target.clone();
            let t_ctrl = target.clone();
            let t_alt = target.clone();
            let t_shift = target.clone();
            let t_mid = target.clone();
            let t_split = target.clone();
            let t_win = target.clone();

            let main_btn = attach_payload_drag(
                row()
                    .key(format!("sidebar/lib/term/recent/{idx}/main"))
                    .role("button")
                    .label(item.name.clone())
                    .grow(1.0)
                    .min_w(0.0)
                    .items_center()
                    .gap(8.0)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .child(icons::terminal(14.0, t.fg_tertiary))
                    .child(
                        text(item.name.clone())
                            .font(theme::text_px(12.5, 18.0, weight::NORMAL))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        open_library_target(s, t_tab.clone(), OpenMode::Tab, None, tx);
                    })
                    .on_press_with(Mods::CMD, move |s: &mut State, tx: &mut Tx| {
                        open_library_target(s, t_cmd.clone(), OpenMode::Pane, None, tx);
                    })
                    .on_press_with(Mods::CTRL, move |s: &mut State, tx: &mut Tx| {
                        open_library_target(s, t_ctrl.clone(), OpenMode::Pane, None, tx);
                    })
                    .on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
                        open_library_target(s, t_alt.clone(), OpenMode::Pane, None, tx);
                    })
                    .on_press_with(Mods::SHIFT, move |s: &mut State, tx: &mut Tx| {
                        open_library_target(s, t_shift.clone(), OpenMode::Window, None, tx);
                    })
                    .on_middle_press(move |s: &mut State, tx: &mut Tx| {
                        open_library_target(s, t_mid.clone(), OpenMode::Pane, None, tx);
                    }),
                target.payload.clone(),
                item.name.clone(),
            );

            let mut hover_btns = row()
                .key(format!("sidebar/lib/term/recent/{idx}/hover-btns"))
                .items_center()
                .gap(2.0)
                .group_opacity(0.0, 1.0)
                .child(
                    el().key(format!("sidebar/lib/term/recent/{idx}/split"))
                        .role("button")
                        .label("Open in split pane")
                        .help("Open in split pane")
                        .size(20.0, 20.0)
                        .center()
                        .radius(5.0)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .hover_fill(t.sidebar_accent)
                        .child(icons::columns_2(12.0, t.fg_secondary))
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            open_library_target(s, t_split.clone(), OpenMode::Pane, None, tx);
                        }),
                );

            if can_popout {
                hover_btns = hover_btns.child(
                    el().key(format!("sidebar/lib/term/recent/{idx}/win"))
                        .role("button")
                        .label("Open in new window")
                        .help("Open in new window")
                        .size(20.0, 20.0)
                        .center()
                        .radius(5.0)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .hover_fill(t.sidebar_accent)
                        .child(icons::app_window(12.0, t.fg_secondary))
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            open_library_target(s, t_win.clone(), OpenMode::Window, None, tx);
                        }),
                );
            }

            recent = recent.child(
                row()
                    .key(format!("sidebar/lib/term/recent/{idx}/{}", item.shell))
                    .hover_group()
                    .w_full()
                    .items_center()
                    .gap(4.0)
                    .px(8.0)
                    .py(5.0)
                    .radius(radius::SM)
                    .hover_fill(t.sidebar_accent.alpha(0.6))
                    .child(main_btn)
                    .child(
                        text(rel)
                            .font(theme::text_px(11.0, 14.0, weight::NORMAL).features("'tnum' 1"))
                            .color(t.fg_tertiary)
                            .group_opacity(1.0, 0.0),
                    )
                    .child(hover_btns),
            );
        }

        root = root
            .child(
                el().key("sidebar/lib/term/recent-sep")
                    .w_full()
                    .h(1.0)
                    .fill(t.border_subtle),
            )
            .child(recent);
    }

    root
}
