//! Port of `crates/desktop/ui/src/lib/tile-shell.ts` and `lib/sidebar-corner.ts`:
//! - Shell chrome coordination (macOS traffic-light `cornerPad` on the top-left `first` pane,
//!   `CornerTabs` horizontal start inset, and `SidebarToggle` visibility rule).
//! - Terminal tile close-hook tracking (`endsOnClose`: closing a spawned shell tile ends its
//!   backing PTY via `shell_close` unless explicitly handed off via `keep_shell_on_close`).
//! Owned by lane `panes-adapter-core`.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use crate::app::State;
use crate::panes::{TileKind, TileRecord};
use crate::wire::methods::ShellClose;

/// Horizontal clearance in points matching `pl-20` (5rem) when macOS traffic lights sit directly
/// over the workspace top-left corner (sidebar completely hidden or mobile).
pub const CORNER_INSET_HIDDEN: f32 = 80.0;

/// Horizontal clearance in points matching `pl-6` (1.5rem) when the collapsed 56pt icon rail sits
/// to the left of the workspace so the red/yellow/green traffic lights partially overhang.
pub const CORNER_INSET_RAIL: f32 = 24.0;

#[derive(Default)]
struct ShellCloseRegistry {
    /// Terminals explicitly handed off (e.g. popped out to another window) — do not close on detach.
    handed_off: HashSet<String>,
    /// Terminals already sent `shell_close` — ensures idempotent shutdown.
    ended: HashSet<String>,
}

fn registry() -> &'static Mutex<ShellCloseRegistry> {
    static REG: OnceLock<Mutex<ShellCloseRegistry>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(ShellCloseRegistry::default()))
}

/// True when the pane at top-left (`first`) must reserve macOS traffic-light padding.
pub fn needs_corner_pad(s: &State, is_first_panel: bool) -> bool {
    if !is_first_panel || s.new_chat.is_popout {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        s.panes.is_mobile || !s.sidebar.shell.open
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = s;
        false
    }
}

/// Horizontal start inset (in points) for `CornerTabs` / top-left pane header:
/// `80.0` (5 rem) when sidebar is fully hidden; `24.0` (1.5 rem) beside the collapsed icon rail;
/// `0.0` when the expanded sidebar owns the top-left corner, in pop-out windows, or off macOS.
pub fn corner_tab_inset(s: &State) -> f32 {
    if s.new_chat.is_popout {
        return 0.0;
    }
    #[cfg(target_os = "macos")]
    {
        if s.panes.is_mobile {
            CORNER_INSET_HIDDEN
        } else if s.sidebar.shell.open {
            0.0
        } else if s.sidebar.shell.rail_enabled {
            CORNER_INSET_RAIL
        } else {
            CORNER_INSET_HIDDEN
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = s;
        0.0
    }
}

/// True when the top-left pane (or empty workspace) should show the inline `SidebarToggle` button.
/// Mirrors `headerToggle(open, isMobile, rail)` in `lib/sidebar-corner.ts`.
pub fn needs_sidebar_toggle(s: &State, is_first_panel: bool) -> bool {
    if !is_first_panel || s.new_chat.is_popout {
        return false;
    }
    let open = s.sidebar.shell.open;
    let rail = !open && s.sidebar.shell.rail_enabled;
    s.panes.is_mobile || (!open && !rail)
}

/// Extract a terminal ID from a `/terminals/<id>` view path (percent-decoding the segment).
pub fn terminal_of_path(path: &str) -> Option<String> {
    let trimmed = path.trim();
    let rest = trimmed.strip_prefix("/terminals/")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let seg = &rest[..end];
    if seg.is_empty() {
        return None;
    }
    Some(percent_decode(seg))
}

/// Mark a terminal shell as handed off so closing its pane in this window does NOT terminate it.
/// Mirrors `keepShellOnClose` in `lib/tile-shell.ts`.
pub fn keep_shell_on_close(id: &str) {
    if let Ok(mut reg) = registry().lock() {
        reg.handed_off.insert(id.to_owned());
    }
}

/// Send `shell_close` for a terminal id idempotently.
/// Mirrors `endShell` in `lib/tile-shell.ts`.
pub fn end_shell(s: &State, id: &str) {
    let should_send = if let Ok(mut reg) = registry().lock() {
        reg.handed_off.remove(id);
        reg.ended.insert(id.to_owned())
    } else {
        false
    };
    if should_send {
        s.rpc.fire::<ShellClose>((id.to_owned(), None));
    }
}

fn shell_id_of_tile(tile: &TileRecord) -> Option<String> {
    match tile.kind {
        TileKind::View => tile
            .props
            .get("path")
            .and_then(|v| v.as_str())
            .and_then(terminal_of_path),
        TileKind::Terminals => tile
            .props
            .get("shell")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| (!tile.key.is_empty()).then(|| tile.key.clone())),
        _ => None,
    }
}

/// True when closing `tile` should also end its backing shell PTY (`endsOnClose: true` on a
/// `/terminals/<id>` view tile or `Terminals` tile, unless handed off via [`keep_shell_on_close`]).
/// Mirrors `endsShellOnClose` in `lib/tile-shell.ts`.
pub fn ends_shell_on_close(tile: &TileRecord) -> bool {
    let ends = tile
        .props
        .get("endsOnClose")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !ends {
        return false;
    }
    let Some(id) = shell_id_of_tile(tile) else {
        return false;
    };
    if let Ok(reg) = registry().lock() {
        if reg.handed_off.contains(&id) {
            return false;
        }
    }
    true
}

/// Called when a tile leaf is closed from the workspace: if it is a spawned terminal view with
/// `endsOnClose: true` and has not been handed off to a popout window, terminates the shell.
pub fn handle_tile_closed(s: &State, tile: &TileRecord) {
    if !ends_shell_on_close(tile) {
        return;
    }
    let Some(id) = shell_id_of_tile(tile) else {
        return;
    };
    let handed_off = if let Ok(mut reg) = registry().lock() {
        reg.handed_off.remove(&id)
    } else {
        false
    };
    if !handed_off {
        end_shell(s, &id);
    }
}

/// Clear module-level shell close tracking (for deterministic headless tests).
#[cfg(test)]
pub fn reset_shell_tracking() {
    if let Ok(mut reg) = registry().lock() {
        reg.handed_off.clear();
        reg.ended.clear();
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
