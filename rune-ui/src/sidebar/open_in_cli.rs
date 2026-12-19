//! Port of `crates/desktop/ui/src/components/sidebar/OpenInCli.ts`.
//!
//! Validates session IDs against shell injection (`^[A-Za-z0-9_-]+$`), spawns a local engine shell
//! (`methods::EngineShell`), and types `t --resume <id>` via `methods::ShellInput`.
//! Owned by the `sidebar-menu` lane.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::rpc::{ConnState, RpcError};
use crate::sidebar::library_popover::UserTerminalItem;
use crate::wire::methods;

/// The longest a fresh shell is waited on for its first output before the command is typed anyway.
pub const SHELL_READY_MS: u64 = 3_000;

/// The longest a tile queued for a workspace that is not mounted yet (`pendingDrop`) is waited on
/// to be laid out.
pub const TILE_READY_MS: u64 = 2_000;

static SHELL_SEQ: AtomicU64 = AtomicU64::new(0);

/// Validate that a session ID matches `^[A-Za-z0-9_-]+$` so it cannot carry shell syntax.
fn is_safe_session_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Build the safe shell command with an optional bundled CLI path (`OpenInCli.ts` `cliCommand`).
///
/// Single-quotes `bin` for a POSIX shell (`'` -> `'\''`); falls back to `t` on `PATH`.
fn cli_command_with_bin(session_id: Option<&str>, bin: Option<&str>) -> Option<String> {
    if let Some(id) = session_id
        && !is_safe_session_id(id)
    {
        return None;
    }
    let exe = match bin.map(str::trim).filter(|b| !b.is_empty()) {
        Some(path) => format!("'{}'", path.replace('\'', "'\\''")),
        None => "t".to_owned(),
    };
    match session_id {
        None => Some(exe),
        Some(id) => Some(format!("{exe} --resume {id}")),
    }
}

/// Generate a fresh shell id (never `"main"`), matching `store/terminals.ts` `freshShellId`.
fn fresh_shell_id() -> String {
    let seq = SHELL_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let ts = now_ms();
    format!("term-{ts:x}-{seq:x}")
}

/// Format an `engine_shell` RPC error, turning older-peer `-32015`/`-32601` errors into a clear
/// update hint (matching `CreateTerminal.tsx` `formatTerminalError`).
fn format_terminal_error(err: &RpcError, machine: &str) -> String {
    let lower = err.message.to_ascii_lowercase();
    if err.code == -32015
        || err.code == -32601
        || lower.contains("method not found")
        || lower.contains("older version of theuth")
        || lower.contains("older theuth")
    {
        let label = machine.trim();
        let name = if label.is_empty() {
            "This machine"
        } else {
            label
        };
        return format!(
            "{name} is running an older version of Theuth without terminal support — update Theuth on {name}."
        );
    }
    err.message.clone()
}

/// True when the local desktop engine is active and `Open in CLI` can run.
///
/// Mirrors `OpenInCli.ts` `canOpenInCli`: desktop layout (non-mobile) with the local engine
/// connected (`ConnState::Open`).
pub fn can_open_in_cli(s: &State) -> bool {
    matches!(s.conn, ConnState::Open)
}

/// Build the safe shell command (`t` or `t --resume <id>`); returns `None` for unsafe IDs.
pub fn cli_command(session_id: Option<&str>) -> Option<String> {
    cli_command_with_bin(session_id, None)
}

/// Spawn a local engine shell and send the CLI resume command (sets status notice on refusal/result).
///
/// Mirrors `OpenInCli.ts` `openInCli`:
/// 1. Validates `session_id` via [`cli_command`].
/// 2. Verifies [`can_open_in_cli`].
/// 3. Spawns a fresh local shell via `methods::EngineShell` (`engine = None`, fresh `shell` id).
/// 4. Records the terminal in `s.sidebar.library.user_terminals` and sends `<command>\r` via
///    `methods::ShellInput`.
/// 5. Records a status notice (since the in-app Terminal view is not yet ported).
pub fn open_in_cli(s: &mut State, session_id: Option<String>) {
    let Some(command) = cli_command(session_id.as_deref()) else {
        s.new_chat.status_notice = Some(
            "Cannot open this session in the CLI: its id has unexpected characters.".to_owned(),
        );
        return;
    };

    if !can_open_in_cli(s) {
        s.new_chat.status_notice = Some(
            "Open in CLI needs this computer\u{2019}s own engine; switch to This Mac (or PC) first."
                .to_owned(),
        );
        return;
    }

    let machine = s
        .pickers
        .mesh
        .as_ref()
        .map(|m| m.self_name.trim())
        .filter(|n| !n.is_empty())
        .unwrap_or("This machine")
        .to_owned();
    let term_name = format!("{machine} terminal");
    let shell_id = fresh_shell_id();

    s.rpc.call::<methods::EngineShell>(
        (None, Some(shell_id), None, None),
        move |s, res, _tx| match res {
            Err(err) => {
                s.new_chat.status_notice = Some(format_terminal_error(&err, &machine));
            }
            Ok(opened) => {
                // Remember the spawned terminal in Library state (deduping by engine + shell).
                let exists = s
                    .sidebar
                    .library
                    .user_terminals
                    .iter()
                    .any(|t| t.engine == opened.engine && t.shell == opened.shell);
                if !exists {
                    s.sidebar.library.user_terminals.push(UserTerminalItem {
                        shell: opened.shell.clone(),
                        engine: opened.engine.clone(),
                        name: term_name.clone(),
                        created_ms: now_ms(),
                    });
                }

                let shell_for_notice = opened.shell.clone();
                let cmd_for_notice = command.clone();
                let machine_for_notice = machine.clone();
                let input_line = format!("{command}\r");

                s.rpc.call::<methods::ShellInput>(
                    (opened.shell, Some(input_line), None, Some(opened.engine)),
                    move |s, input_res, _tx| match input_res {
                        Ok(()) => {
                            s.new_chat.status_notice = Some(format!(
                                "TODO: Terminal view is not ported yet — ran `{cmd_for_notice}` in shell {shell_for_notice} on {machine_for_notice}."
                            ));
                        }
                        Err(err) => {
                            s.new_chat.status_notice = Some(err.message);
                        }
                    },
                );
            }
        },
    );
}
