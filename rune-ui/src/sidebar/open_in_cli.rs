//! Port of `crates/desktop/ui/src/components/sidebar/OpenInCli.ts`.
//!
//! Validates session IDs against shell injection (`^[A-Za-z0-9_-]+$`), spawns a local engine shell
//! (`methods::EngineShell`), and types `t --resume <id>` via `methods::ShellInput`.
//! Owned by the `sidebar-menu` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use crate::app::State;

/// True when the local desktop engine is active and `Open in CLI` can run.
pub fn can_open_in_cli(s: &State) -> bool {
    todo!("sidebar-menu: can_open_in_cli")
}

/// Build the safe shell command (`t` or `t --resume <id>`); returns `None` for unsafe IDs.
pub fn cli_command(session_id: Option<&str>) -> Option<String> {
    todo!("sidebar-menu: cli_command")
}

/// Spawn a local engine shell and send the CLI resume command (sets status notice on refusal/result).
pub fn open_in_cli(s: &mut State, session_id: Option<String>) {
    todo!("sidebar-menu: open_in_cli")
}
