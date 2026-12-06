//! ⌥⌘W on macOS: the Window menu's "Close Tile", routed to the focused window as a `"menu:close-tile"` event.
//!
//! Why the native menu has to carry it (same reason as `menu_edit`): `wry`'s `WryWebView::performKeyEquivalent:`
//! returns `NO` for a child webview (`wry/src/wkwebview/class/wry_web_view.rs`), so AppKit offers every ⌘-chord to
//! `NSApp.mainMenu.performKeyEquivalent:` first and the page's `keydown` (Trellis's `view.close`, `Mod+Alt+W`) only
//! runs if no menu item took the chord. The Window menu's `PredefinedMenuItem::close_window` is ⌘W only (`performClose:`),
//! but AppKit auto-inserts a "Close All" alternate after a Close Window item (⌥⌘W, `closeAll:`): it sends CloseRequested
//! to every window, which `on_window_event` turns into a hide of the main window (`lib.rs`) while its tile shells live on.
//! Our item with accelerator ⌘⌥W takes the chord instead (Close All loses its key) and hands it to the webview, which
//! closes the focused tile through `lib/panes.closeFocusedView` (Trellis's own `view.close`, so a tile's `closed` hooks run as for its ×).
//! Windows and Linux have no native menu: Trellis's keymap takes the key there.

use tauri::{AppHandle, Emitter};

/// Tauri event emitted to the focused window; no payload.
pub const EVENT: &str = "menu:close-tile";

pub const ID_CLOSE_TILE: &str = "close-tile";
/// ⌥⌘W, Trellis's `view.close` default. Tauri drops an accelerator it cannot parse silently, hence the test.
pub const ACCEL_CLOSE_TILE: &str = "CmdOrCtrl+Alt+W";

/// Tell the focused window (`main`, `popout-*`, `island`; never an overlay) to close its focused tile.
pub fn dispatch(app: &AppHandle) {
    let Some(win) = crate::menu_edit::focused_window(app) else {
        return;
    };
    if let Err(e) = app.emit_to(win.label(), EVENT, ()) {
        tracing::warn!(window = %win.label(), error = %e, "emit menu:close-tile");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

    #[test]
    fn accelerator_is_option_command_w() {
        // Same grammar as muda's menu accelerators; an unparsable one would vanish without an error.
        let parsed: Shortcut = ACCEL_CLOSE_TILE.parse().expect("parses");
        assert_eq!(
            parsed,
            Shortcut::new(Some(Modifiers::SUPER | Modifiers::ALT), Code::KeyW)
        );
    }

    #[test]
    fn id_is_not_an_edit_item_and_not_the_predefined_close() {
        assert_eq!(crate::menu_edit::Action::from_menu_id(ID_CLOSE_TILE), None);
        assert_ne!(ID_CLOSE_TILE, "quit");
    }
}
