//! Native macOS Edit-menu actions (`Undo`, `Redo`, `Paste as Plain Text`, `Find…`,
//! `Find and Replace…`, `Find Next`, `Find Previous`) routed to the focused webview as
//! `"menu:edit"` Tauri events (or, for `Paste as Plain Text`, armed via `theuth:menu-edit`
//! before invoking `-[WKWebView pasteAsPlainText:]`).
//!
//! Why custom `MenuItem`s instead of `PredefinedMenuItem::undo`/`redo`:
//! - This crate enables Tauri's `unstable` feature (`Cargo.toml`, for `web-*` child webviews),
//!   which causes `tauri-runtime-wry` to construct every window's webview as a `WindowChild`
//!   (`is_child = true`). On macOS, `wry`'s `WryWebView::performKeyEquivalent:` returns `NO`
//!   for child webviews (`wry/src/wkwebview/class/wry_web_view.rs`), so AppKit routes `⌘Z` /
//!   `⇧⌘Z` straight to `NSApp.mainMenu.performKeyEquivalent:` before `WKWebView` ever delivers
//!   a DOM `keydown` to JavaScript.
//! - `PredefinedMenuItem::undo`/`redo` bind to AppKit's responder-chain selectors `undo:` /
//!   `redo:`, which drive WebKit's native `NSUndoManager` (`beforeinput` `historyUndo` /
//!   `historyRedo`). `prosemirror-view` ignores `beforeinput` history events and WebKit cannot
//!   see `y-prosemirror`'s `Y.UndoManager`, so both keyboard `⌘Z`/`⇧⌘Z` and menu-bar clicks
//!   bypass BlockNote's collaborative undo history.
//! - Routing through custom `MenuItem`s emitting `"menu:edit"` to the focused window guarantees
//!   a single path (no double-firing) for both keyboard shortcuts and menu clicks. The UI
//!   listener dispatches `editor.undo()`/`redo()` when BlockNote has focus, CodeMirror commands
//!   when CodeMirror has focus, and falls back to `document.execCommand('undo' | 'redo')` for
//!   plain `<input>` / `<textarea>` fields (skipping xterm).
//! - Embedded `web-*` browser tiles are remote origins with no Tauri IPC listener; when
//!   `NSWindow.firstResponder` belongs to a view outside the host window's own `WKWebView`,
//!   `Undo`/`Redo`/`Paste as Plain Text` are forwarded natively via `NSApp.sendAction:to:from:`.

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{ClassType, MainThreadMarker, msg_send, sel};
use objc2_app_kit::{NSApp, NSView};
use objc2_foundation::{NSError, NSString};
use objc2_web_kit::WKWebView;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

/// Tauri event name emitted to the focused window for Edit-menu actions.
pub const EVENT: &str = "menu:edit";

pub const ID_UNDO: &str = "edit-undo";
pub const ID_REDO: &str = "edit-redo";
/// 165 D5: the Edit-menu item that pastes without the clipboard's HTML (rich paste keeps links).
pub const ID_PASTE_PLAIN: &str = "paste_plain";
pub const ID_FIND: &str = "edit-find";
pub const ID_FIND_REPLACE: &str = "edit-find-replace";
pub const ID_FIND_NEXT: &str = "edit-find-next";
pub const ID_FIND_PREV: &str = "edit-find-prev";

pub const ACCEL_UNDO: &str = "CmdOrCtrl+Z";
pub const ACCEL_REDO: &str = "CmdOrCtrl+Shift+Z";
/// ⇧⌘V: no UI keymap, menu or global shortcut binds it. Tauri drops an accelerator it cannot parse
/// silently, hence the test.
pub const ACCEL_PASTE_PLAIN: &str = "Shift+CmdOrCtrl+V";
pub const ACCEL_FIND: &str = "CmdOrCtrl+F";
pub const ACCEL_FIND_REPLACE: &str = "CmdOrCtrl+Alt+F";
pub const ACCEL_FIND_NEXT: &str = "CmdOrCtrl+G";
pub const ACCEL_FIND_PREV: &str = "CmdOrCtrl+Shift+G";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Undo,
    Redo,
    PastePlain,
    Find,
    FindReplace,
    FindNext,
    FindPrev,
}

impl Action {
    pub fn from_menu_id(id: &str) -> Option<Self> {
        match id {
            ID_UNDO => Some(Self::Undo),
            ID_REDO => Some(Self::Redo),
            ID_PASTE_PLAIN => Some(Self::PastePlain),
            ID_FIND => Some(Self::Find),
            ID_FIND_REPLACE => Some(Self::FindReplace),
            ID_FIND_NEXT => Some(Self::FindNext),
            ID_FIND_PREV => Some(Self::FindPrev),
            _ => None,
        }
    }

    /// String payload emitted on [`EVENT`].
    pub const fn payload(self) -> &'static str {
        match self {
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::PastePlain => "paste-plain",
            Self::Find => "find",
            Self::FindReplace => "find-replace",
            Self::FindNext => "find-next",
            Self::FindPrev => "find-prev",
        }
    }

    fn native_selector(self) -> Option<Sel> {
        match self {
            Self::Undo => Some(sel!(undo:)),
            Self::Redo => Some(sel!(redo:)),
            Self::PastePlain => Some(sel!(pasteAsPlainText:)),
            Self::Find | Self::FindReplace | Self::FindNext | Self::FindPrev => None,
        }
    }
}

/// True for windows that can receive Edit-menu actions (`main`, `popout-*`, `island`).
/// Excludes non-interactive `overlay-*` panels.
pub fn is_edit_target(label: &str) -> bool {
    !label.starts_with(crate::point::OVERLAY_PREFIX)
}

pub(crate) fn focused_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.webview_windows()
        .into_values()
        .find(|w| is_edit_target(w.label()) && w.is_focused().unwrap_or(false))
        .or_else(|| {
            app.get_webview_window("main")
                .filter(|w| w.is_visible().unwrap_or(false))
        })
}

fn emit(app: &AppHandle, label: &str, action: Action) {
    if let Err(e) = app.emit_to(label, EVENT, action.payload()) {
        tracing::warn!(window = %label, action = action.payload(), error = %e, "emit menu:edit");
    }
}

/// When `NSWindow.firstResponder` is an `NSView` outside the host window's own `WKWebView`
/// (i.e. an embedded `web-*` child webview tile), forward native Cocoa `undo:` / `redo:`
/// through the responder chain and return `true`.
fn forward_to_child_webview(host_view: *mut std::ffi::c_void, action_sel: Sel) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let host = host_view.cast::<AnyObject>();
    if host.is_null() {
        return false;
    }
    // SAFETY: `with_webview` runs on the main thread with a live `WKWebView` (`NSView` subclass).
    // `window`, `firstResponder`, `isKindOfClass:`, `isDescendantOf:`, and `sendAction:to:from:`
    // are standard AppKit selectors that tolerate nil targets/senders.
    unsafe {
        let ns_window: *mut AnyObject = msg_send![host, window];
        if ns_window.is_null() {
            return false;
        }
        let responder: *mut AnyObject = msg_send![ns_window, firstResponder];
        if responder.is_null() {
            return false;
        }
        let is_view: Bool = msg_send![responder, isKindOfClass: NSView::class()];
        if !is_view.as_bool() {
            return false;
        }
        let in_host: Bool = msg_send![responder, isDescendantOf: host];
        if in_host.as_bool() {
            return false;
        }
        let app = NSApp(mtm);
        let _: Bool = msg_send![
            &*app,
            sendAction: action_sel,
            to: std::ptr::null_mut::<AnyObject>(),
            from: std::ptr::null_mut::<AnyObject>()
        ];
        true
    }
}

/// Dispatch `"paste-plain"` synchronously into the page before invoking `-[WKWebView pasteAsPlainText:]`.
///
/// Running `pasteAsPlainText:` inside WebKit's `evaluateJavaScript:completionHandler:` guarantees
/// BlockNote's `PlainPasteTracker` is armed before WebKit fires the DOM `paste` event (no async
/// IPC race), keeps native plain-text paste working for `<input>`/`<textarea>`/Composer/CodeMirror
/// without `navigator.clipboard.readText()` permission issues, and lets any listener that handles
/// `'paste-plain'` directly opt out via `event.preventDefault()`.
fn dispatch_paste_plain(host_view: *mut std::ffi::c_void) {
    if forward_to_child_webview(host_view, sel!(pasteAsPlainText:)) {
        return;
    }
    if host_view.is_null() {
        return;
    }
    // SAFETY: `with_webview` runs on the main thread with a live `WKWebView`. Retaining it keeps
    // the view valid until WebKit invokes the completion handler on the main thread.
    let Some(wk) = (unsafe { Retained::retain(host_view.cast::<WKWebView>()) }) else {
        return;
    };
    let wk_for_cb = wk.clone();
    let done = RcBlock::new(move |result: *mut AnyObject, _error: *mut NSError| {
        let prevented = unsafe { result.as_ref() }
            .and_then(|r| r.downcast_ref::<NSString>())
            .is_some_and(|s| s.to_string() == "prevented");
        if prevented {
            return;
        }
        // SAFETY: completion handler runs on the main thread and `wk_for_cb` retains the view.
        unsafe {
            let raw = Retained::as_ptr(&wk_for_cb).cast::<AnyObject>();
            if (*raw).class().responds_to(sel!(pasteAsPlainText:)) {
                let () = msg_send![raw, pasteAsPlainText: std::ptr::null_mut::<AnyObject>()];
            }
        }
    });
    let script = NSString::from_str(
        "window.dispatchEvent(new CustomEvent('theuth:menu-edit',{detail:'paste-plain',cancelable:true})) ? 'ok' : 'prevented'",
    );
    // SAFETY: main thread, valid NSString and retained RcBlock; WebKit copies the block and runs
    // it once on the main thread after the script completes.
    unsafe {
        wk.evaluateJavaScript_completionHandler(&script, Some(&*done));
    }
}

/// Dispatch an Edit-menu [`Action`] to the currently focused window.
pub fn dispatch(app: &AppHandle, action: Action) {
    let Some(win) = focused_window(app) else {
        return;
    };
    let label = win.label().to_owned();
    if action == Action::PastePlain {
        if let Err(e) = win.with_webview(move |wv| dispatch_paste_plain(wv.inner())) {
            tracing::warn!(window = %win.label(), action = action.payload(), error = %e, "menu:edit paste_plain dispatch");
        }
    } else if let Some(native_sel) = action.native_selector() {
        let handle = app.clone();
        if let Err(e) = win.with_webview(move |wv| {
            if !forward_to_child_webview(wv.inner(), native_sel) {
                emit(&handle, &label, action);
            }
        }) {
            tracing::warn!(window = %win.label(), action = action.payload(), error = %e, "menu:edit webview dispatch");
        }
    } else {
        emit(app, &label, action);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accelerators_parse() {
        // Same grammar as muda's menu accelerators; an unparsable one would vanish without an error.
        for accel in [
            ACCEL_UNDO,
            ACCEL_REDO,
            ACCEL_PASTE_PLAIN,
            ACCEL_FIND,
            ACCEL_FIND_REPLACE,
            ACCEL_FIND_NEXT,
            ACCEL_FIND_PREV,
        ] {
            assert!(
                accel
                    .parse::<tauri_plugin_global_shortcut::Shortcut>()
                    .is_ok(),
                "failed to parse accelerator: {accel}"
            );
        }
    }

    #[test]
    fn menu_ids_map_to_expected_payloads() {
        let cases = [
            (ID_UNDO, Action::Undo, "undo"),
            (ID_REDO, Action::Redo, "redo"),
            (ID_PASTE_PLAIN, Action::PastePlain, "paste-plain"),
            (ID_FIND, Action::Find, "find"),
            (ID_FIND_REPLACE, Action::FindReplace, "find-replace"),
            (ID_FIND_NEXT, Action::FindNext, "find-next"),
            (ID_FIND_PREV, Action::FindPrev, "find-prev"),
        ];
        for (id, expected_action, expected_payload) in cases {
            let action = Action::from_menu_id(id).expect("known menu id");
            assert_eq!(action, expected_action);
            assert_eq!(action.payload(), expected_payload);
        }
        assert_eq!(Action::from_menu_id("unknown"), None);
    }

    #[test]
    fn edit_target_excludes_overlays() {
        assert!(is_edit_target("main"));
        assert!(is_edit_target("popout-1"));
        assert!(is_edit_target("island"));
        assert!(!is_edit_target("overlay-0"));
    }
}
